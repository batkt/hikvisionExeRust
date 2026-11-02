use anyhow::Result;
use log::{error, info};
use reqwest::Client;
use serde::Serialize;
use std::time::Duration;
use tokio::sync::mpsc;

use crate::config::ServerConfig;

pub struct PlateEvent {
    pub plate:        String,
    pub camera_ip:    String,
    pub barilgiin_id: Option<String>,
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
    #[serde(rename = "zurag", skip_serializing_if = "Option::is_none")]
    zurag: Option<String>,
}

fn to_base64(data: &[u8]) -> String {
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

pub async fn run_plate_service(server: ServerConfig, mut rx: mpsc::Receiver<PlateEvent>) {
    while let Some(event) = rx.recv().await {
        if let Err(e) = send_plate(&server, &event).await {
            error!("Явуулахад алдаа ({}): {}", event.plate, e);
        }
    }
}

async fn send_plate(server: &ServerConfig, event: &PlateEvent) -> Result<()> {
    let client = Client::builder()
        .timeout(Duration::from_secs(server.timeout_secs))
        .danger_accept_invalid_certs(true)
        .build()?;

    let url = server.url.clone();

    // Зургийг дискнээс уншиж Base64 болгох (Клоуд сервер рүү бодит зураг очно)
    let zurag_value = if let Some(ref rel_path) = event.image_path {
        let parts: Vec<&str> = rel_path.split(['/', '\\']).collect();
        if parts.len() == 2 {
            if let Some(bytes) = crate::image_store::read_image(parts[0], parts[1]) {
                Some(format!("data:image/jpeg;base64,{}", to_base64(&bytes)))
            } else {
                Some(rel_path.clone())
            }
        } else {
            Some(rel_path.clone())
        }
    } else {
        None
    };

    let resp = client
        .post(&url)
        .bearer_auth(&server.token)
        .json(&Payload {
            mashini_dugaar: event.plate.clone(),
            camera_ip:      event.camera_ip.clone(),
            barilgiin_id:   event.barilgiin_id.clone(),
            zurag:          zurag_value,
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
