//! Plate event-ийг серверт илгээнэ.
//!
//! Зураг серверт явахгүй: энэ компьютер дээр үлдэж, event-д зөвхөн заалт
//! (`pc:<agent>/<огноо>/<файл>`) явна. Админ зургийг `tunnel.rs`-ээр шууд харна.
//! Event бүрийг тусад нь (зэрэг) илгээнэ — нэг удаан хүсэлт дараагийн машиныг
//! хүлээлгэхгүй.

use anyhow::Result;
use log::{error, info};
use reqwest::Client;
use serde::Serialize;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

use crate::config::ServerConfig;

pub struct PlateEvent {
    pub plate:        String,
    pub camera_ip:    String,
    pub barilgiin_id: Option<String>,
    /// `YYYY-MM-DD/<file>.jpg` — snapshot энэ замд (арын task-аар) хадгалагдана.
    pub image_path:   Option<String>,
}

#[derive(Serialize)]
struct Payload {
    #[serde(rename = "mashiniiDugaar")]
    mashini_dugaar: String,
    #[serde(rename = "CAMERA_IP")]
    camera_ip: String,
    #[serde(rename = "barilgiinId", skip_serializing_if = "Option::is_none")]
    barilgiin_id: Option<String>,
    /// `pc:...` заалт
    #[serde(rename = "zurag", skip_serializing_if = "Option::is_none")]
    zurag: Option<String>,
}

pub fn to_base64(data: &[u8]) -> String {
    const CHARSET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        result.push(CHARSET[((triple >> 18) & 63) as usize] as char);
        result.push(CHARSET[((triple >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            result.push(CHARSET[((triple >> 6) & 63) as usize] as char);
        } else {
            result.push('=');
        }
        if chunk.len() > 2 {
            result.push(CHARSET[(triple & 63) as usize] as char);
        } else {
            result.push('=');
        }
    }
    result
}

/// `2026-11-16/file.jpg` → `pc:AGENT/2026-11-16/file.jpg`
pub fn pc_ref(agent: &str, rel_path: &str) -> String {
    format!("pc:{agent}/{}", rel_path.replace('\\', "/"))
}

pub async fn run_plate_service(server: ServerConfig, mut rx: mpsc::Receiver<PlateEvent>) {
    let client = match Client::builder()
        .timeout(Duration::from_secs(server.timeout_secs))
        .danger_accept_invalid_certs(true)
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            error!("HTTP client үүсгэж чадсангүй: {e}");
            return;
        }
    };
    let agent = server.agent_name();
    let server = Arc::new(server);

    while let Some(event) = rx.recv().await {
        let (client, server, agent) = (client.clone(), server.clone(), agent.clone());
        tokio::spawn(async move {
            if let Err(e) = send_plate(&client, &server, &agent, &event).await {
                error!("Явуулахад алдаа ({}): {}", event.plate, e);
            }
        });
    }
}

async fn send_plate(client: &Client, server: &ServerConfig, agent: &str, event: &PlateEvent) -> Result<()> {
    let resp = client
        .post(&server.url)
        .bearer_auth(&server.token)
        .json(&Payload {
            mashini_dugaar: event.plate.clone(),
            camera_ip:      event.camera_ip.clone(),
            barilgiin_id:   event.barilgiin_id.clone(),
            zurag:          event.image_path.as_deref().map(|p| pc_ref(agent, p)),
        })
        .send()
        .await?;

    let status = resp.status();
    let body   = resp.text().await.unwrap_or_default();

    if status.is_success() {
        info!("Амжилттай явуулсан: {} (zurag: {:?}) → {}", event.plate, event.image_path, body);
    } else {
        error!("Сервер алдаа {} дугаарт: {} — {}", event.plate, status, body);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pc_ref_format() {
        assert_eq!(
            pc_ref("HIK-PC", "2026-11-16/101010_5103УКУ_192_168_1_64.jpg"),
            "pc:HIK-PC/2026-11-16/101010_5103УКУ_192_168_1_64.jpg"
        );
    }
}
