//! Hikvision ISAPI alertStream-ийг сонсож дугааруудыг унших модуль.
//!
//! Camera бүр дээр тусдаа task (tokio::spawn) болж ажиллана.
//! Тасралтгүй холболт: алдаа гарвал 5 секунд хүлээгээд дахин холбогдоно.
//! Камер 2 ба түүнээс олон удаа дараалан холбогдож чадахгүй бол
//! системийн мэдэгдлийг (ParkEase notification) дэлгэцэнд гаргана.

use anyhow::{anyhow, Result};
use futures_util::TryStreamExt;
use log::{error, info, warn};
use reqwest::Client;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;
use tokio::time::sleep;
use tokio_util::io::StreamReader;

use crate::config::CameraEntry;
use crate::notifier;
use crate::plate_service::PlateEvent;

/// Camera-тай alertStream нээж, тасрахгүйгээр сонсоно.
pub async fn run_plate_listener(
    camera:       CameraEntry,
    barilgiin_id: Option<String>,
    tx:           mpsc::Sender<PlateEvent>,
) {
    let mut fail_count: u32 = 0;

    loop {
        info!("{}: alertStream холбогдож байна...", camera.ip);
        match connect_and_listen(&camera, &barilgiin_id, &tx).await {
            Ok(()) => {
                fail_count = 0;
                warn!("{}: stream хаагдлаа, 5 секундын дараа дахин холбогдоно", camera.ip);
            }
            Err(e) => {
                fail_count += 1;
                let err_str = e.to_string();
                let is_busy = err_str.contains("deviceError")
                    || err_str.contains("500 Internal Server Error")
                    || err_str.contains("196608");
                let is_network_offline = !is_busy && (
                    err_str.contains("timed out")
                    || err_str.contains("connection refused")
                    || err_str.contains("os error 10060")
                    || err_str.contains("os error 10061")
                    || err_str.contains("os error 10065")
                    || err_str.contains("error sending request")
                    || err_str.contains("No route to host")
                );

                if is_busy {
                    warn!(
                        "{}: Камер онлайн байгаа ч alertStream завгүй байна (Device Error 196608). Камерын өмнөх сессийг чөлөөлөхийг хүлээж байна ({} удаа дараалан)",
                        camera.ip, fail_count
                    );
                    sleep(Duration::from_secs(8)).await;
                    continue;
                } else {
                    error!("{}: stream алдаа ({} удаа дараалан): {}", camera.ip, fail_count, e);
                    if fail_count >= 5 && is_network_offline {
                        notifier::notify_camera_offline(&camera.ip);
                    }
                }
            }
        }
        sleep(Duration::from_secs(5)).await;
    }
}

async fn connect_and_listen(
    camera:       &CameraEntry,
    barilgiin_id: &Option<String>,
    tx:           &mpsc::Sender<PlateEvent>,
) -> Result<()> {
    // Persistent event stream must NEVER have an overall request timeout!
    // A timeout drops the connection and causes HTTP 500 (Device Error 196608).
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .tcp_keepalive(Duration::from_secs(10))
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .build()?;

    let url = format!(
        "http://{}:{}/ISAPI/Event/notification/alertStream",
        camera.ip, camera.port
    );

    // Step 1: unauthenticated request to get the auth challenge
    let first = client
        .get(&url)
        .timeout(Duration::from_secs(15))
        .send()
        .await?;

    let resp = if first.status() == 401 {
        let www_auth = first
            .headers()
            .get("www-authenticate")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();

        if www_auth.to_lowercase().starts_with("digest") {
            let mut prompt = digest_auth::parse(&www_auth)?;
            let ctx = digest_auth::AuthContext::new(
                &camera.username,
                &camera.password,
                "/ISAPI/Event/notification/alertStream",
            );
            let auth = prompt.respond(&ctx)?.to_header_string();
            client.get(&url).header("Authorization", auth).send().await?
        } else {
            // Basic auth fallback
            client
                .get(&url)
                .basic_auth(&camera.username, Some(&camera.password))
                .send()
                .await?
        }
    } else {
        first
    };

    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(anyhow!("{}: HTTP {} хариу — {}", camera.ip, status, body));
    }

    info!("{}: stream нээгдлээ, дугаар хүлээж байна...", camera.ip);

    // Step 2: read the stream line by line
    let stream = resp
        .bytes_stream()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e));
    read_plates(BufReader::new(StreamReader::new(stream)), Some(camera), &camera.ip, barilgiin_id, tx).await
}

/// multipart alertStream-ээс `<licensePlate>` утгуудыг уншиж emit хийнэ.
/// Урсгалд ANPR зургууд (JPEG) холилдож ирдэг тул буруу UTF-8 мөрүүдийг алгасна.
async fn read_plates<R: AsyncBufRead + Unpin>(
    reader:       R,
    camera:       Option<&CameraEntry>,
    camera_ip:    &str,
    barilgiin_id: &Option<String>,
    tx:           &mpsc::Sender<PlateEvent>,
) -> Result<()> {
    let mut lines = reader.lines();

    const OPEN:  &str = "<licensePlate>";
    const CLOSE: &str = "</licensePlate>";

    let mut pending: Option<String> = None;

    loop {
        let line = match lines.next_line().await {
            Ok(Some(l)) => l,
            Ok(None) => break,
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                pending = None;
                continue;
            }
            Err(e) => return Err(e.into()),
        };

        let mut rest = line.as_str();
        loop {
            if let Some(buf) = pending.as_mut() {
                if let Some(end) = rest.find(CLOSE) {
                    buf.push_str(rest[..end].trim());
                    let plate = pending.take().unwrap();
                    if !emit_plate(plate, camera, camera_ip, barilgiin_id, tx).await {
                        return Ok(());
                    }
                    rest = &rest[end + CLOSE.len()..];
                    continue;
                } else {
                    buf.push_str(rest.trim());
                    break;
                }
            }

            if let Some(start) = rest.find(OPEN) {
                let after = &rest[start + OPEN.len()..];
                if let Some(end) = after.find(CLOSE) {
                    let plate = after[..end].trim().to_string();
                    if !emit_plate(plate, camera, camera_ip, barilgiin_id, tx).await {
                        return Ok(());
                    }
                    rest = &after[end + CLOSE.len()..];
                } else {
                    pending = Some(after.trim().to_string());
                    break;
                }
            } else {
                break;
            }
        }
    }

    Ok(())
}

/// Уншсан дугаарыг log-лоод, машины зургийг хадгалж plate_service рүү явуулна.
async fn emit_plate(
    plate:        String,
    camera:       Option<&CameraEntry>,
    camera_ip:    &str,
    barilgiin_id: &Option<String>,
    tx:           &mpsc::Sender<PlateEvent>,
) -> bool {
    let plate = plate.trim().to_string();

    if plate.is_empty() {
        return true;
    }

    if plate.contains('<') || plate.contains('>') {
        warn!("{}: XML tag-тай холилдсон дугаарыг алгаслаа: {:?}", camera_ip, plate);
        return true;
    }

    let hex = plate
        .as_bytes()
        .iter()
        .map(|b| format!("{:02X}", b))
        .collect::<Vec<_>>()
        .join("-");
    info!("{}: дугаар={} RAW={}", camera_ip, plate, hex);

    // Хаалгыг snapshot хүлээлгэхгүй: зургийн замыг урьдчилан гаргаж event-ийг
    // шууд илгээнэ, snapshot-ыг арын task татаж яг тэр замд хадгална.
    let image_path = camera.map(|cam| {
        let rel = crate::image_store::plan_plate_image_path(&plate, camera_ip);
        let (cam, rel_c, plate_c, ip_c) = (cam.clone(), rel.clone(), plate.clone(), camera_ip.to_string());
        tokio::spawn(async move {
            let bytes = match crate::isapi::request_bytes(&cam, "/ISAPI/Streaming/channels/101/picture").await {
                Ok(b) => Some(b),
                Err(_) => crate::isapi::request_bytes(&cam, "/ISAPI/Streaming/channels/1/picture").await.ok(),
            };
            match bytes {
                Some(b) => {
                    // Шахалт CPU ашигладаг тул async thread-ийг хаахгүй
                    let _ = tokio::task::spawn_blocking(move || {
                        if let Err(e) = crate::image_store::save_plate_image_at(&rel_c, &plate_c, &ip_c, "hikvision", &b) {
                            warn!("{ip_c}: зураг хадгалж чадсангүй: {e}");
                        }
                    })
                    .await;
                }
                None => warn!("{ip_c}: snapshot авч чадсангүй ({plate_c})"),
            }
        });
        rel
    });

    tx.send(PlateEvent {
        plate,
        camera_ip: camera_ip.to_string(),
        barilgiin_id: barilgiin_id.clone(),
        image_path,
    })
    .await
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn collect(data: Vec<u8>) -> Vec<String> {
        let (tx, mut rx) = mpsc::channel(16);
        read_plates(BufReader::new(&data[..]), None, "192.168.1.64", &None, &tx).await.unwrap();
        drop(tx);
        let mut out = Vec::new();
        while let Some(ev) = rx.recv().await { out.push(ev.plate); }
        out
    }

    #[tokio::test]
    async fn parses_anpr_multipart_with_images() {
        let mut data = Vec::new();
        data.extend_from_slice(b"---------------------------7e13971310878\r\nContent-Type: application/xml; charset=\"UTF-8\"\r\n\r\n");
        data.extend_from_slice(b"<eventType>heartBeat</eventType>\r\n");
        data.extend_from_slice(b"---------------------------7e13971310878\r\nContent-Type: application/xml\r\n\r\n");
        data.extend_from_slice("<ANPR>\r\n<country>76</country>\r\n<licensePlate>5103УКУ</licensePlate>\r\n<line>1</line>\r\n</ANPR>\r\n".as_bytes());
        data.extend_from_slice(b"---------------------------7e13971310878\r\nContent-Type: image/jpeg\r\n\r\n");
        data.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0, 0x80, 0x81, 0xFE, b'\n', 0xC3, 0x28, 0xFF, 0xD9, b'\r', b'\n']);
        data.extend_from_slice("<licensePlate>\r\n9117УБӨ\r\n</licensePlate>\r\n".as_bytes());

        assert_eq!(collect(data).await, vec!["5103УКУ", "9117УБӨ"]);
    }
}
