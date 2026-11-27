//! Зураг дамжуулах холболт (tunnel).
//!
//! Зогсоолын компьютер NAT-ын ард байдаг тул сервер шууд холбогдож чадахгүй.
//! Иймээс агент өөрөө серверийн socket.io `/zogsoolAgent` namespace руу гаднаас
//! холбогдож байнга холболттой байна. Админ зураг харах үед сервер
//! `zuragAvya {id, zam}` илгээж, агент дискнээс уншаад `zuragKhariu` буцаана.
//! Зураг серверт хадгалагдахгүй.

use std::sync::Arc;
use std::time::Duration;

use futures_util::FutureExt;
use rust_socketio::asynchronous::{Client, ClientBuilder};
use rust_socketio::{Event, Payload, TransportType};
use serde_json::{json, Value};
use tokio::sync::Notify;

use crate::config::ServerConfig;
use crate::image_store::compress_jpeg;
use crate::plate_service::to_base64;

/// Snapshot event-ээс хойш арын task-аар хадгалагддаг тул шинэ зураг хэдэн
/// зуун ms-ийн дараа л диск дээр гарч ирж магадгүй — тэр хооронд дахин оролдоно.
const READ_RETRIES: u32 = 6;
const READ_RETRY_DELAY: Duration = Duration::from_millis(300);

fn read_event_image(rel_path: &str) -> Option<Vec<u8>> {
    let (date, file) = rel_path.split_once('/')?;
    crate::image_store::read_image(date, file)
}

async fn read_with_retry(zam: String) -> Option<Vec<u8>> {
    for attempt in 0..=READ_RETRIES {
        let z = zam.clone();
        if let Ok(Some(bytes)) = tokio::task::spawn_blocking(move || read_event_image(&z).map(compress_jpeg)).await {
            return Some(bytes);
        }
        if attempt < READ_RETRIES {
            tokio::time::sleep(READ_RETRY_DELAY).await;
        }
    }
    None
}

const NAMESPACE: &str = "/zogsoolAgent";
/// Холболт амьд эсэхийг шалгах интервал.
const PING_INTERVAL: Duration = Duration::from_secs(60);

/// Серверээс ирсэн `{id, zam}`-ийг задлана. `zam` = `YYYY-MM-DD/<file>.jpg`.
/// Агент талд ч path traversal-аас хамгаална.
fn parse_request(text: &str) -> Option<(String, String)> {
    let mut v: Value = serde_json::from_str(text).ok()?;
    if let Value::String(inner) = &v {
        v = serde_json::from_str(inner).ok()?;
    }
    if let Value::Array(mut arr) = v {
        v = if arr.is_empty() { return None } else { arr.remove(0) };
    }
    let id = v.get("id")?.as_str()?.to_string();
    let zam = v.get("zam")?.as_str()?.to_string();
    if id.is_empty() || id.len() > 64 || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    Some((id, zam))
}

fn valid_rel_path(zam: &str) -> bool {
    let Some((date, file)) = zam.split_once('/') else { return false };
    let date_ok = date.len() == 10
        && date.chars().enumerate().all(|(i, c)| if i == 4 || i == 7 { c == '-' } else { c.is_ascii_digit() });
    let lower = file.to_lowercase();
    date_ok
        && !file.is_empty()
        && !file.contains(['/', '\\'])
        && !file.contains("..")
        && (lower.ends_with(".jpg") || lower.ends_with(".jpeg"))
}

async fn handle_request(payload: Payload, client: Client) {
    let Payload::String(text) = payload else { return };
    let Some((id, zam)) = parse_request(&text) else {
        log::warn!("TUNNEL | буруу хүсэлт: {text}");
        return;
    };

    let khariu = if valid_rel_path(&zam) {
        match read_with_retry(zam.clone()).await {
            Some(bytes) => {
                log::info!("TUNNEL | зураг илгээв {zam} ({} KB)", bytes.len() / 1024);
                json!({ "id": id, "ok": true, "data": to_base64(&bytes) })
            }
            None => json!({ "id": id, "ok": false, "aldaa": "oldsongui" }),
        }
    } else {
        json!({ "id": id, "ok": false, "aldaa": "buruu_zam" })
    };

    if let Err(e) = client.emit("zuragKhariu", khariu).await {
        log::warn!("TUNNEL | хариу илгээж чадсангүй: {e}");
    }
}

/// Үүрд ажиллана: холбогдох → салвал backoff-той дахин холбогдох.
pub async fn run_tunnel(cfg: ServerConfig) {
    let url = cfg.tunnel_url();
    let agent = cfg.agent_name();
    let token = cfg.token.clone();
    let mut failures: u32 = 0;

    log::info!("TUNNEL | {url}{NAMESPACE} агент={agent}");

    loop {
        let closed = Arc::new(Notify::new());
        let on_close = closed.clone();
        let on_error = closed.clone();

        let connected = ClientBuilder::new(url.clone())
            .namespace(NAMESPACE)
            .transport_type(TransportType::Websocket)
            .auth(json!({ "token": token, "agentNer": agent }))
            .on("zuragAvya", |payload, client| handle_request(payload, client).boxed())
            .on(Event::Close, move |_, _| {
                let c = on_close.clone();
                async move { c.notify_one() }.boxed()
            })
            .on(Event::Error, move |p, _| {
                let c = on_error.clone();
                async move {
                    log::warn!("TUNNEL | алдаа: {p:?}");
                    c.notify_one()
                }
                .boxed()
            })
            .connect()
            .await;

        match connected {
            Ok(client) => {
                failures = 0;
                log::info!("TUNNEL | холбогдлоо");
                // Close/Error ирэх эсвэл ping амжилтгүй болох хүртэл хүлээнэ
                loop {
                    tokio::select! {
                        _ = closed.notified() => break,
                        _ = tokio::time::sleep(PING_INTERVAL) => {
                            if client.emit("amid", json!({})).await.is_err() {
                                break;
                            }
                        }
                    }
                }
                let _ = client.disconnect().await;
                log::warn!("TUNNEL | салсан, дахин холбогдоно");
            }
            Err(e) => {
                failures += 1;
                log::warn!("TUNNEL | холбогдож чадсангүй (#{failures}): {e}");
            }
        }

        let delay = std::cmp::min(3 * 2u64.pow(failures.min(5)), 60);
        tokio::time::sleep(Duration::from_secs(delay)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_server_request_shapes() {
        let want = Some(("abc123".to_string(), "2026-11-16/x.jpg".to_string()));
        assert_eq!(parse_request(r#"{"id":"abc123","zam":"2026-11-16/x.jpg"}"#), want);
        assert_eq!(parse_request(r#""{\"id\":\"abc123\",\"zam\":\"2026-11-16/x.jpg\"}""#), want);
        assert_eq!(parse_request(r#"[{"id":"abc123","zam":"2026-11-16/x.jpg"}]"#), want);
        assert_eq!(parse_request(r#"{"id":"../x","zam":"a"}"#), None);
    }

    /// Бодит сервертэй холбогдох тест (гараар): TUNNEL_TEST_URL, TUNNEL_TEST_TOKEN,
    /// TUNNEL_TEST_AGENT, TUNNEL_TEST_SECS орчны хувьсагчтай ажиллуулна.
    #[tokio::test]
    #[ignore]
    async fn tunnel_live() {
        let url = std::env::var("TUNNEL_TEST_URL").expect("TUNNEL_TEST_URL");
        let cfg = ServerConfig {
            url: format!("{url}/api/zogsoolSdkService"),
            token: std::env::var("TUNNEL_TEST_TOKEN").expect("TUNNEL_TEST_TOKEN"),
            timeout_secs: 5,
            agent_name: std::env::var("TUNNEL_TEST_AGENT").ok(),
            tunnel_url: None,
        };
        // TUNNEL_TEST_FILE=YYYY-MM-DD/name.jpg бол туршилтын зургийг үүсгээд дараа нь устгана
        // (FF D8 FF E0 + 5000×0x07 + FF D9 — сервер талын тест ижил байтыг хүлээнэ).
        let test_file = std::env::var("TUNNEL_TEST_FILE").ok().map(|rel| {
            let p = crate::image_store::get_image_root_dir().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xE0];
            bytes.extend(std::iter::repeat(7u8).take(5000));
            bytes.extend([0xFF, 0xD9]);
            std::fs::write(&p, bytes).unwrap();
            p
        });
        let secs: u64 = std::env::var("TUNNEL_TEST_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(15);
        let _ = tokio::time::timeout(Duration::from_secs(secs), run_tunnel(cfg)).await;
        if let Some(p) = test_file {
            let _ = std::fs::remove_file(p);
        }
    }

    #[test]
    fn rejects_path_traversal() {
        assert!(valid_rel_path("2026-11-16/092641_1234УБА_192_168_1_195.jpg"));
        assert!(!valid_rel_path("../2026-11-16/x.jpg"));
        assert!(!valid_rel_path("2026-11-16/../x.jpg"));
        assert!(!valid_rel_path("2026-11-16/..\\..\\x.jpg"));
        assert!(!valid_rel_path("2026-11-16/config.toml"));
        assert!(!valid_rel_path("..........\\x.jpg"));
    }
}
