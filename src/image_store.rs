//! Parking camera image storage and automated retention cleanup for Hikvision.
//!
//! 1. Saves captured JPEG images to disk under a structured directory:
//!    `<root>/<YYYY-MM-DD>/<HHmmss>_<plate>_<camera_ip>.jpg`
//! 2. Keeps a 10-record rolling memory ring buffer of recent captures for instant API queries.
//! 3. Runs an automated background retention cleaner.

use chrono::{Duration as ChronoDuration, Local, NaiveDate};
use log::{error, info, warn};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

const DEFAULT_RETENTION_DAYS: u64 = 3;
const MAX_RECENT_CAPTURES: usize = 10;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageRecord {
    pub plate: String,
    pub camera_ip: String,
    pub brand: String,
    pub captured_at: String,
    pub relative_path: String,
    pub full_path: String,
    pub size_bytes: usize,
}

static RECENT_CAPTURES: Lazy<Mutex<VecDeque<ImageRecord>>> =
    Lazy::new(|| Mutex::new(VecDeque::with_capacity(MAX_RECENT_CAPTURES)));

/// Returns the configured or best root storage directory for parking images.
/// Prefers `D:\zevtabs\parking_images` to keep C:\ free; falls back to ProgramData or local.
pub fn get_image_root_dir() -> PathBuf {
    let d_drive = Path::new(r"D:\zevtabs");
    if d_drive.exists() {
        let p = d_drive.join("parking_images");
        if fs::create_dir_all(&p).is_ok() {
            return p;
        }
    }

    let program_data = Path::new(r"C:\ProgramData\Zev Detector");
    if program_data.exists() {
        let p = program_data.join("parking_images");
        if fs::create_dir_all(&p).is_ok() {
            return p;
        }
    }

    let local = PathBuf::from("parking_images");
    let _ = fs::create_dir_all(&local);
    local
}

/// Sanitizes a plate or IP string for safe usage in Windows filenames.
fn sanitize_for_filename(input: &str) -> String {
    input
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect()
}

/// Saves raw JPEG image bytes for a captured plate.
pub fn save_plate_image(
    plate: &str,
    camera_ip: &str,
    brand: &str,
    jpeg_bytes: &[u8],
) -> anyhow::Result<ImageRecord> {
    if jpeg_bytes.len() < 4 {
        anyhow::bail!("Image payload too small ({} bytes)", jpeg_bytes.len());
    }

    if jpeg_bytes[0] != 0xFF || jpeg_bytes[1] != 0xD8 {
        warn!("[{camera_ip}] Image payload does not start with JPEG SOI (FF D8)");
    }

    let now = Local::now();
    let date_str = now.format("%Y-%m-%d").to_string();
    let time_str = now.format("%H%M%S").to_string();

    let root = get_image_root_dir();
    let date_dir = root.join(&date_str);
    fs::create_dir_all(&date_dir)?;

    let clean_plate = sanitize_for_filename(plate);
    let clean_ip = sanitize_for_filename(camera_ip);
    let filename = format!("{time_str}_{clean_plate}_{clean_ip}.jpg");
    let target_path = date_dir.join(&filename);

    fs::write(&target_path, jpeg_bytes)?;

    let relative_path = format!("{date_str}/{filename}");
    let record = ImageRecord {
        plate: plate.to_string(),
        camera_ip: camera_ip.to_string(),
        brand: brand.to_string(),
        captured_at: now.format("%Y-%m-%d %H:%M:%S").to_string(),
        relative_path,
        full_path: target_path.to_string_lossy().to_string(),
        size_bytes: jpeg_bytes.len(),
    };

    // Maintain recent 10 captures FIFO
    {
        let mut list = RECENT_CAPTURES.lock().unwrap();
        if list.len() >= MAX_RECENT_CAPTURES {
            list.pop_front();
        }
        list.push_back(record.clone());
    }

    info!(
        "[{camera_ip}] Plate image saved: {} ({} KB)",
        target_path.display(),
        jpeg_bytes.len() / 1024
    );

    Ok(record)
}

/// Returns a clone of the most recent 10 image capture records.
/// If in-memory buffer is empty (e.g. after service restart), scans disk for recent JPGs.
pub fn get_recent_captures() -> Vec<ImageRecord> {
    let mut list = RECENT_CAPTURES.lock().unwrap();
    if list.is_empty() {
        let root = get_image_root_dir();
        if let Ok(entries) = fs::read_dir(&root) {
            let mut date_dirs: Vec<_> = entries
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                .collect();
            date_dirs.sort_by_key(|d| d.file_name());
            date_dirs.reverse();

            for d in date_dirs.into_iter().take(3) {
                let date_str = d.file_name().to_string_lossy().to_string();
                if let Ok(files) = fs::read_dir(d.path()) {
                    let mut jpgs: Vec<_> = files
                        .filter_map(|f| f.ok())
                        .filter(|f| {
                            let name = f.file_name().to_string_lossy().to_string();
                            name.ends_with(".jpg") || name.ends_with(".jpeg")
                        })
                        .collect();
                    jpgs.sort_by_key(|f| f.file_name());
                    jpgs.reverse();

                    for f in jpgs.into_iter() {
                        if list.len() >= MAX_RECENT_CAPTURES {
                            break;
                        }
                        let filename = f.file_name().to_string_lossy().to_string();
                        let raw_base = filename.trim_end_matches(".jpg").trim_end_matches(".jpeg");
                        let parts: Vec<&str> = raw_base.split('_').collect();
                        let (time_part, plate, ip) = if parts.len() >= 3 {
                            (parts[0], parts[1], parts[2..].join("."))
                        } else {
                            ("", raw_base, String::new())
                        };
                        let time_formatted = if time_part.len() == 6 {
                            format!("{}:{}:{}", &time_part[0..2], &time_part[2..4], &time_part[4..6])
                        } else {
                            time_part.to_string()
                        };
                        let size = f.metadata().map(|m| m.len() as usize).unwrap_or(0);
                        list.push_back(ImageRecord {
                            plate: plate.to_string(),
                            camera_ip: ip.replace('_', "."),
                            brand: "Hikvision".to_string(),
                            captured_at: format!("{date_str} {time_formatted}"),
                            relative_path: format!("{date_str}/{filename}"),
                            full_path: f.path().to_string_lossy().to_string(),
                            size_bytes: size,
                        });
                    }
                }
                if list.len() >= MAX_RECENT_CAPTURES {
                    break;
                }
            }
        }
    }
    list.iter().cloned().collect()
}

/// Safely retrieves the raw bytes of an image under the root storage directory,
/// preventing path traversal.
pub fn read_image(date_str: &str, filename: &str) -> Option<Vec<u8>> {
    let clean_date = sanitize_for_filename(date_str);
    let base_name = filename
        .trim_end_matches(".jpg")
        .trim_end_matches(".jpeg");
    let clean_file = format!("{}.jpg", sanitize_for_filename(base_name));

    let root = get_image_root_dir();
    let candidate = root.join(&clean_date).join(&clean_file);

    if candidate.exists() && candidate.is_file() {
        return fs::read(&candidate).ok();
    }

    // Fallback search across date directories in root
    if let Ok(entries) = fs::read_dir(&root) {
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                let sub_cand = entry.path().join(&clean_file);
                if sub_cand.exists() && sub_cand.is_file() {
                    return fs::read(&sub_cand).ok();
                }
            }
        }
    }
    None
}

/// Deletes images and date directories older than `retention_days`.
pub fn purge_expired_images(retention_days: u64) -> (usize, u64) {
    let root = get_image_root_dir();
    if !root.exists() {
        return (0, 0);
    }

    let cutoff_date = Local::now().date_naive() - ChronoDuration::days(retention_days as i64);
    let mut deleted_count = 0;
    let mut freed_bytes = 0;

    let entries = match fs::read_dir(&root) {
        Ok(e) => e,
        Err(err) => {
            error!("Failed to read image directory for cleanup: {err}");
            return (0, 0);
        }
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }

        let dir_name = match path.file_name().and_then(|n| n.to_str()) {
            Some(n) => n,
            None => continue,
        };

        if let Ok(dir_date) = NaiveDate::parse_from_str(dir_name, "%Y-%m-%d") {
            if dir_date < cutoff_date {
                if let Ok(files) = fs::read_dir(&path) {
                    for file in files.flatten() {
                        let fp = file.path();
                        if let Ok(meta) = fp.metadata() {
                            freed_bytes += meta.len();
                        }
                        if fs::remove_file(&fp).is_ok() {
                            deleted_count += 1;
                        }
                    }
                }
                let _ = fs::remove_dir(&path);
                info!("Purged expired parking image directory: {dir_name}");
            }
        }
    }

    (deleted_count, freed_bytes)
}

/// Launches background retention cleanup task running every 6 hours.
pub fn start_retention_cleaner(retention_days: Option<u64>) {
    let days = retention_days.unwrap_or(DEFAULT_RETENTION_DAYS);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(6 * 3600));
        loop {
            interval.tick().await;
            let (count, bytes) = purge_expired_images(days);
            if count > 0 {
                info!(
                    "Automated retention cleaner: removed {count} expired images, freed {:.2} MB",
                    bytes as f64 / (1024.0 * 1024.0)
                );
            }
        }
    });
}
