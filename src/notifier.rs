use once_cell::sync::Lazy;
use std::collections::HashMap;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

static LAST_NOTIFIED: Lazy<Mutex<HashMap<String, Instant>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
const NOTIFY_COOLDOWN: Duration = Duration::from_secs(1800); // 30 минут тутамд хамгийн ихдээ 1 удаа // 3 минут тутамд хамгийн ихдээ 1 удаа

pub fn notify_camera_offline(ip: &str) {
    let mut map = LAST_NOTIFIED.lock().unwrap();
    if let Some(last) = map.get(ip) {
        if last.elapsed() < NOTIFY_COOLDOWN {
            return;
        }
    }
    map.insert(ip.to_string(), Instant::now());

    let title = format!("⚠️ HIKVISION КАМЕР ОФЛАЙН БАЙНА ({ip})");
    let msg = format!(
        "Hikvision камер сүлжээнээс салсан байна!\nIP хаяг: {ip}."
    );
    let advice = "Камерын тэжээл болон LAN кабелийг шалгана уу.";

    log::warn!("[NOTIFY] Windows Warning: {} — {}", title, msg.replace('\n', " "));

    let ps_script = std::path::Path::new(r"C:\ProgramData\Zev Detector\show_alert.ps1");
    if ps_script.exists() {
        let t = title.clone();
        let m = msg.clone();
        let a = advice.to_string();
        std::thread::spawn(move || {
            let _ = Command::new("powershell")
                .args([
                    "-NoProfile",
                    "-ExecutionPolicy", "Bypass",
                    "-WindowStyle", "Hidden",
                    "-File", r"C:\ProgramData\Zev Detector\show_alert.ps1",
                    "-Title", &t,
                    "-Message", &m,
                    "-Advice", &a,
                    "-Severity", "Warning",
                    "-TimeoutSecs", "25",
                ])
                .spawn();
        });
        return;
    }

    show_windows_toast(&title, &msg);
}

fn show_windows_toast(title: &str, body: &str) {
    let title_esc = title.replace('\'', "''").replace('"', "`\"");
    let body_esc = body.replace('\'', "''").replace('"', "`\"");

    let ps_code = format!(
        "[void] [System.Reflection.Assembly]::LoadWithPartialName('System.Windows.Forms'); \
         $n = New-Object System.Windows.Forms.NotifyIcon; \
         $n.Icon = [System.Drawing.SystemIcons]::Warning; \
         $n.Visible = $true; \
         $n.ShowBalloonTip(9000, '{title_esc}', '{body_esc}', [System.Windows.Forms.ToolTipIcon]::Warning); \
         Start-Sleep -Seconds 10; \
         $n.Dispose();"
    );

    let _ = Command::new("powershell")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps_code])
        .spawn();
}
