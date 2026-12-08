#![cfg_attr(not(target_os = "macos"), allow(unused))]

use base64::{engine::general_purpose::STANDARD, Engine as _};
use chrono::{DateTime, Local, NaiveDate};
use keyring::Entry;
use regex::Regex;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashSet, fs, path::PathBuf, process::Command, time::Duration};
use tao::{
    dpi::{LogicalSize, PhysicalPosition},
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    window::{Fullscreen, Window, WindowBuilder},
};
use tray_icon::menu::{MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use wry::{WebView, WebViewBuilder};

const KEYCHAIN_SERVICE: &str = "com.schoolview.portal";
const SETTINGS_FILE: &str = "settings.json";

#[cfg(target_os = "macos")]
#[link(name = "SchoolviewSparkleBridge", kind = "dylib")]
extern "C" {
    fn schoolview_sparkle_start() -> i32;
    fn schoolview_sparkle_check_for_updates();
}

#[derive(Deserialize)]
struct LoginAttemptResponse {
    meta: Option<LoginAttemptMeta>,
}

#[derive(Deserialize)]
struct LoginAttemptMeta {
    next_action: Option<String>,
}

#[derive(Deserialize)]
struct AuthResponse {
    success: bool,
    #[serde(default)]
    token: String,
}

#[derive(Clone, Debug)]
struct StudentInfo {
    pupil_id: Option<String>,
    full_name: String,
    email: String,
    year_group: String,
    form: String,
    academic_house: String,
    school: String,
    portrait: Option<String>,
    rewards: Option<Vec<PupilReward>>,
    attendance: Option<AttendanceSummary>,
}

#[derive(Clone, Debug)]
struct PupilReward {
    date: String,
    teacher: String,
    notes: String,
    reason: String,
    subject: String,
}

#[derive(Clone, Debug)]
struct AttendanceSummary {
    total_marks: usize,
    absent_marks: usize,
}

#[derive(Clone, Debug)]
struct Lesson {
    date: NaiveDate,
    start: DateTime<Local>,
    end: DateTime<Local>,
    subject: String,
    period: String,
    room: String,
    teacher: String,
}

#[derive(Clone, Debug)]
struct PortalData {
    student: StudentInfo,
    lessons: Vec<Lesson>,
    clubs: Vec<Lesson>,
}

fn entry(account: &str) -> Result<Entry, String> {
    Entry::new(KEYCHAIN_SERVICE, account).map_err(|e| e.to_string())
}

fn save_secret(account: &str, value: &str) -> Result<(), String> {
    entry(account)?
        .set_password(value)
        .map_err(|e| e.to_string())
}

fn read_secret(account: &str) -> Result<String, String> {
    entry(account)?
        .get_password()
        .map_err(|error| error.to_string())
}

fn ask_text(prompt: &str, default: &str, hidden: bool) -> Result<String, String> {
    let escaped_prompt = prompt.replace('\\', "\\\\").replace('"', "\\\"");
    let escaped_default = default.replace('\\', "\\\\").replace('"', "\\\"");
    let script = if hidden {
        format!(
            "set r to display dialog \"{}\" default answer \"{}\" with hidden answer buttons {{\"Cancel\", \"Save\"}} default button \"Save\"\ntext returned of r",
            escaped_prompt, escaped_default
        )
    } else {
        format!(
            "set r to display dialog \"{}\" default answer \"{}\" buttons {{\"Cancel\", \"Save\"}} default button \"Save\"\ntext returned of r",
            escaped_prompt, escaped_default
        )
    };

    let output = Command::new("osascript")
        .args(["-e", &script])
        .output()
        .map_err(|e| format!("Could not open macOS dialog: {e}"))?;

    if !output.status.success() {
        return Err("Cancelled".to_string());
    }

    String::from_utf8(output.stdout)
        .map(|s| s.trim_end().to_string())
        .map_err(|e| e.to_string())
}

fn normalize_portal_url(input: &str) -> Result<String, String> {
    let url = reqwest::Url::parse(input.trim())
        .map_err(|_| "Enter a valid portal URL, including https://.".to_string())?;
    if url.scheme() != "https" {
        return Err("The portal URL must use https://.".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Do not include a username or password in the portal URL.".to_string());
    }
    Ok(url.origin().ascii_serialization())
}

fn prompt_portal_url(default: &str) -> Option<String> {
    let input = ask_text(
        "Paste the full portal URL, including https:// (for example https://portal.example.edu):",
        default,
        false,
    )
    .ok()?;
    match normalize_portal_url(&input) {
        Ok(url) => Some(url),
        Err(error) => {
            notify("Schoolview", &error);
            None
        }
    }
}

fn open_portal_login(portal_url: &str) -> Result<(), String> {
    let origin = reqwest::Url::parse(portal_url).map_err(|error| error.to_string())?;
    let login_url = origin.join("login").map_err(|error| error.to_string())?;
    let status = Command::new("open")
        .arg(login_url.as_str())
        .status()
        .map_err(|error| format!("Could not open the portal login page: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err("Could not open the portal login page.".to_string())
    }
}

fn notify(title: &str, message: &str) {
    let title = title.replace('\\', "\\\\").replace('"', "\\\"");
    let message = message.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!(
        "display notification \"{}\" with title \"{}\"",
        message, title
    );
    let _ = Command::new("osascript").args(["-e", &script]).status();
}

fn set_credentials() -> bool {
    let current_username = read_secret("username").unwrap_or_default();

    let username = match ask_text("Portal email:", &current_username, false) {
        Ok(value) if !value.trim().is_empty() => value.trim().to_string(),
        Ok(_) => {
            notify("Schoolview", "Email cannot be empty.");
            return false;
        }
        Err(_) => return false,
    };

    let password = match ask_text("Portal password:", "", true) {
        Ok(value) if !value.is_empty() => value,
        Ok(_) => {
            notify("Schoolview", "Password cannot be empty.");
            return false;
        }
        Err(_) => return false,
    };

    if let Err(error) =
        save_secret("username", &username).and_then(|_| save_secret("password", &password))
    {
        notify(
            "Schoolview",
            &format!("Could not save credentials: {error}"),
        );
        return false;
    }

    notify(
        "Schoolview",
        "Credentials saved in macOS Keychain. Checking them now…",
    );
    true
}

fn extract_stryver(html: &str) -> Option<String> {
    let patterns = [
        r#"(?i)["']?stryver["']?\s*[:=]\s*["']([A-Za-z0-9_-]{12,})["']"#,
        r#"(?i)name=["']stryver["'][^>]*value=["']([^"']+)["']"#,
        r#"(?i)value=["']([^"']+)["'][^>]*name=["']stryver["']"#,
    ];

    for pattern in patterns {
        if let Ok(regex) = Regex::new(pattern) {
            if let Some(captures) = regex.captures(html) {
                if let Some(value) = captures.get(1) {
                    return Some(value.as_str().to_string());
                }
            }
        }
    }
    None
}

fn relationship_id(value: &Value, relationship: &str) -> String {
    value
        .pointer(&format!("/relationships/{relationship}/data/id"))
        .map(|v| match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Not available".to_string())
}

fn relationship_name(value: &Value, relationship: &str) -> String {
    value
        .pointer(&format!(
            "/relationships/{relationship}/data/attributes/name"
        ))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| relationship_id(value, relationship))
}

fn parse_student_profile(value: &Value) -> Option<StudentInfo> {
    let record = value.get("data")?.as_array()?.first()?;
    let attributes = record.get("attributes")?;
    let first = attributes.get("first_name")?.as_str()?.trim();
    let last = attributes.get("last_name")?.as_str()?.trim();
    if first.is_empty() || last.is_empty() {
        return None;
    }

    Some(StudentInfo {
        pupil_id: record.get("id").and_then(|id| match id {
            Value::String(value) if !value.trim().is_empty() => Some(value.clone()),
            Value::Number(value) => Some(value.to_string()),
            _ => None,
        }),
        full_name: format!("{first} {last}"),
        email: attributes
            .get("email")
            .and_then(Value::as_str)
            .unwrap_or("Not available")
            .to_string(),
        year_group: relationship_name(record, "year_group"),
        form: relationship_id(record, "form"),
        academic_house: relationship_id(record, "academic_house"),
        school: relationship_name(record, "school"),
        portrait: None,
        rewards: None,
        attendance: None,
    })
}

fn rewards_widget(value: &Value) -> Option<&Value> {
    value
        .pointer("/data/0/relationships/widgets/data")?
        .as_array()?
        .iter()
        .find(|widget| {
            widget
                .pointer("/attributes/title")
                .and_then(Value::as_str)
                .is_some_and(|title| title.to_lowercase().contains("reward"))
        })
}

fn rewards_widget_id(value: &Value) -> Option<String> {
    rewards_widget(value)?
        .get("id")
        .map(|id| match id {
            Value::String(value) => value.clone(),
            Value::Number(value) => value.to_string(),
            _ => String::new(),
        })
        .filter(|id| !id.is_empty())
}

fn parse_pupil_rewards(value: &Value) -> Option<Vec<PupilReward>> {
    let rows = value.get("pupilRewards")?.as_array()?;
    Some(
        rows.iter()
            .filter_map(|row| {
                Some(PupilReward {
                    date: row.get("date")?.as_str()?.to_string(),
                    teacher: row
                        .get("teacher")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    notes: row
                        .get("notes")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    reason: row
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    subject: row
                        .get("subject")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                })
            })
            .collect(),
    )
}

fn parse_attendance_summary(value: &Value) -> Option<AttendanceSummary> {
    let rows = value
        .as_array()
        .or_else(|| value.get("attendances").and_then(Value::as_array))
        .or_else(|| value.get("pupilAttendance").and_then(Value::as_array))
        .or_else(|| value.get("attendance").and_then(Value::as_array))
        .or_else(|| value.get("data").and_then(Value::as_array))?;
    let absent_marks = rows
        .iter()
        .filter(|row| {
            ["attendanceType", "name"].iter().any(|field| {
                row.get(field).and_then(Value::as_str).is_some_and(|value| {
                    let value = value.to_lowercase();
                    value.contains("absent")
                        || value.contains("absence")
                        || value.contains("authorised")
                        || value.contains("authorized")
                })
            })
        })
        .count();
    Some(AttendanceSummary {
        total_marks: rows.len(),
        absent_marks,
    })
}

fn extract_portrait(html: &str) -> Option<String> {
    let regex = Regex::new(
        r#"(?is)<img\b[^>]*\bsrc\s*=\s*["']data:image/png;base64,([A-Za-z0-9+/=]+)["'][^>]*>"#,
    )
    .ok()?;
    for capture in regex.captures_iter(html) {
        let Some(encoded) = capture.get(1).map(|value| value.as_str()) else {
            continue;
        };
        let Ok(bytes) = STANDARD.decode(encoded) else {
            continue;
        };
        if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" {
            continue;
        }
        let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
        let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
        if width >= 100
            && height >= 120
            && height > width
            && u64::from(height) <= u64::from(width) * 2
        {
            return Some(format!("data:image/png;base64,{encoded}"));
        }
    }
    None
}

fn parse_lessons(value: &Value) -> Vec<Lesson> {
    let Some(entries) = value.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut lessons = Vec::new();
    for item in entries {
        let Some(attributes) = item.get("attributes") else {
            continue;
        };
        let (Some(start_raw), Some(end_raw)) = (
            attributes.get("start").and_then(Value::as_str),
            attributes.get("end").and_then(Value::as_str),
        ) else {
            continue;
        };
        let (Ok(start_utc), Ok(end_utc)) = (
            DateTime::parse_from_rfc3339(start_raw),
            DateTime::parse_from_rfc3339(end_raw),
        ) else {
            continue;
        };
        let start = start_utc.with_timezone(&Local);
        let end = end_utc.with_timezone(&Local);
        let staff = item
            .pointer("/relationships/staff/data/attributes/name")
            .and_then(Value::as_str)
            .unwrap_or("Teacher not listed");
        lessons.push(Lesson {
            date: start.date_naive(),
            start,
            end,
            subject: attributes
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("Lesson")
                .to_string(),
            period: attributes
                .get("period_name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            room: attributes
                .get("location")
                .and_then(Value::as_str)
                .unwrap_or("Room not listed")
                .to_string(),
            teacher: staff.to_string(),
        });
    }
    lessons.sort_by(|a, b| a.start.cmp(&b.start));
    lessons
}

fn sign_in(week_offset: i64, portal_url: String) -> Result<PortalData, String> {
    let portal_url = normalize_portal_url(&portal_url)?;
    let portal_origin = reqwest::Url::parse(&portal_url)
        .map_err(|_| "The saved portal URL is invalid. Update it in Settings.".to_string())?;
    let endpoint = |path: &str| {
        portal_origin
            .join(path)
            .map_err(|_| format!("Could not construct the portal address for {path}."))
    };
    let login_page_url = endpoint("login")?;
    let login_attempt_url = endpoint("api/v2/login-attempt")?;
    let auth_url = endpoint("api/auth")?;
    let student_url = endpoint("api/student/")?;
    let dashboard_url = endpoint("api/student/current/dashboard")?;
    let timetable_url = endpoint("api/calendar-entry/timetable")?;
    let cocurricular_url = endpoint("api/cocurricular-event")?;
    let username = read_secret("username")
        .map_err(|_| "Not signed in. Add your portal email in Settings.".to_string())?;
    let password = read_secret("password")
        .map_err(|_| "Not signed in. Add your portal password in Settings.".to_string())?;

    let client = Client::builder()
        .cookie_store(true)
        .timeout(Duration::from_secs(25))
        .user_agent("Schoolview/0.8")
        .build()
        .map_err(|_| "Could not initialise the HTTPS client.".to_string())?;

    let login_page = client
        .get(login_page_url.clone())
        .header("Accept", "text/html,application/xhtml+xml")
        .send()
        .map_err(|_| "Could not load the portal login page.".to_string())?;

    if !login_page.status().is_success() {
        return Err(format!(
            "Login page returned HTTP {}.",
            login_page.status().as_u16()
        ));
    }

    let html = login_page
        .text()
        .map_err(|_| "Could not read the login page.".to_string())?;
    let stryver = extract_stryver(&html).ok_or_else(|| {
        "Could not find the current stryver value on the login page. The portal may have changed its login page.".to_string()
    })?;

    let attempt_response = client
        .post(login_attempt_url)
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .header("Origin", portal_origin.origin().ascii_serialization())
        .header("Referer", login_page_url.as_str())
        .header("X-Requested-With", "XmlHttpRequest")
        .json(&json!({
            "type": "login-attempt",
            "id": username,
            "attributes": { "action": "init", "provider": "local" }
        }))
        .send()
        .map_err(|_| "Could not submit the email step.".to_string())?;

    if !attempt_response.status().is_success() {
        return Err(format!(
            "Email step returned HTTP {}.",
            attempt_response.status().as_u16()
        ));
    }

    let attempt: LoginAttemptResponse = attempt_response
        .json()
        .map_err(|_| "The portal returned an unreadable email-step response.".to_string())?;
    let next_action = attempt
        .meta
        .and_then(|meta| meta.next_action)
        .ok_or_else(|| "The email-step response did not include meta.next_action.".to_string())?;

    if next_action != "password" {
        return Err(format!(
            "The portal requested an unexpected step: {next_action}."
        ));
    }

    let auth_payload = json!({
        "stryver": stryver,
        "target_once_logged_in": STANDARD.encode(portal_url.as_bytes()),
        "set_session_variables": "true",
        "client_id": username,
        "client_secret": password,
        "stay_logged_in": false
    });
    let encoded_body = urlencoding::encode(&auth_payload.to_string()).into_owned();

    let auth_response = client
        .post(auth_url)
        .header("Accept", "application/json, text/javascript, */*; q=0.01")
        .header("Content-Type", "application/json")
        .header("Origin", portal_origin.origin().ascii_serialization())
        .header("Referer", login_page_url.as_str())
        .header("X-Requested-With", "XmlHttpRequest")
        .body(encoded_body)
        .send()
        .map_err(|_| "Could not submit the password to the portal.".to_string())?;

    if !auth_response.status().is_success() {
        return Err(format!(
            "Authentication returned HTTP {}.",
            auth_response.status().as_u16()
        ));
    }

    let auth: AuthResponse = auth_response
        .json()
        .map_err(|_| "The portal returned an unreadable authentication response.".to_string())?;

    if !auth.success || auth.token.trim().is_empty() {
        return Err(
            "The portal rejected the login. Check your saved email and password.".to_string(),
        );
    }

    let student_response = client
        .get(student_url)
        .header("Accept", "application/json, text/plain, */*")
        .header("Referer", login_page_url.as_str())
        .send()
        .map_err(|_| {
            "Login succeeded, but the student profile could not be reached.".to_string()
        })?;

    if !student_response.status().is_success() {
        return Err(format!(
            "Login succeeded, but student profile returned HTTP {}.",
            student_response.status().as_u16()
        ));
    }

    let profile: Value = student_response.json().map_err(|_| {
        "Login succeeded, but the student profile response was not valid JSON.".to_string()
    })?;
    let mut student = parse_student_profile(&profile).ok_or_else(|| {
        "Login succeeded, but the student profile did not contain the expected details.".to_string()
    })?;

    if let Some(pupil_id) = student.pupil_id.as_deref() {
        let rewards_url = endpoint(&format!(
            "api/pupil/{}/reward",
            urlencoding::encode(pupil_id)
        ))?;
        student.rewards = client
            .get(rewards_url)
            .header("Accept", "application/json, text/plain, */*")
            .header("Referer", login_page_url.as_str())
            .send()
            .ok()
            .filter(|response| response.status().is_success())
            .and_then(|response| response.json::<Value>().ok())
            .and_then(|rewards| parse_pupil_rewards(&rewards));

        let attendance_url = endpoint(&format!(
            "api/pupil/{}/attendance",
            urlencoding::encode(pupil_id)
        ))?;
        student.attendance = client
            .get(attendance_url)
            .header("Accept", "application/json, text/plain, */*")
            .header("Referer", login_page_url.as_str())
            .send()
            .ok()
            .filter(|response| response.status().is_success())
            .and_then(|response| response.json::<Value>().ok())
            .and_then(|attendance| parse_attendance_summary(&attendance));
    }

    let dashboard = client
        .get(dashboard_url)
        .header("Accept", "application/json, text/plain, */*")
        .header("Referer", login_page_url.as_str())
        .send()
        .ok()
        .filter(|response| response.status().is_success())
        .and_then(|response| response.json::<Value>().ok());
    if let Some(dashboard) = dashboard {
        if let Some(widget_id) = rewards_widget_id(&dashboard) {
            let rewards_url = endpoint(&format!("rewards/{widget_id}"))?;
            student.portrait = client
                .get(rewards_url)
                .header("Accept", "text/html")
                .header("Referer", login_page_url.as_str())
                .send()
                .ok()
                .filter(|response| response.status().is_success())
                .and_then(|response| response.text().ok())
                .and_then(|html| extract_portrait(&html));
        }
    }

    let timetable_response = client
        .get(timetable_url)
        .query(&[
            (
                "filter[start][gte]",
                (Local::now().date_naive() + chrono::Duration::days(week_offset * 7))
                    .and_hms_opt(0, 0, 0)
                    .unwrap()
                    .format("%Y-%m-%dT%H:%M:%S")
                    .to_string(),
            ),
            (
                "filter[start][lt]",
                (Local::now().date_naive() + chrono::Duration::days((week_offset + 1) * 7))
                    .and_hms_opt(0, 0, 0)
                    .unwrap()
                    .format("%Y-%m-%dT%H:%M:%S")
                    .to_string(),
            ),
        ])
        .header("Accept", "application/json, text/plain, */*")
        .header("Referer", login_page_url.as_str())
        .send()
        .map_err(|_| "Signed in, but the timetable could not be reached.".to_string())?;

    if !timetable_response.status().is_success() {
        return Err(format!(
            "Signed in, but timetable returned HTTP {}.",
            timetable_response.status().as_u16()
        ));
    }

    let timetable: Value = timetable_response
        .json()
        .map_err(|_| "Signed in, but the timetable response was not valid JSON.".to_string())?;

    let week_start = Local::now().date_naive() + chrono::Duration::days(week_offset * 7);
    let week_end = week_start + chrono::Duration::days(7);
    let lessons = parse_lessons(&timetable)
        .into_iter()
        .filter(|lesson| lesson.date >= week_start && lesson.date < week_end)
        .collect();
    let clubs = client
        .get(cocurricular_url)
        .query(&[
            (
                "filter[start][gte]",
                week_start
                    .and_hms_opt(0, 0, 0)
                    .unwrap()
                    .format("%Y-%m-%dT%H:%M:%S")
                    .to_string(),
            ),
            (
                "filter[start][lt]",
                week_end
                    .and_hms_opt(0, 0, 0)
                    .unwrap()
                    .format("%Y-%m-%dT%H:%M:%S")
                    .to_string(),
            ),
        ])
        .header("Accept", "application/json, text/plain, */*")
        .header("Referer", login_page_url.as_str())
        .send()
        .ok()
        .filter(|response| response.status().is_success())
        .and_then(|response| response.json::<Value>().ok())
        .map(|events| {
            parse_lessons(&events)
                .into_iter()
                .filter(|event| event.date >= week_start && event.date < week_end)
                .collect()
        })
        .unwrap_or_default();
    Ok(PortalData {
        student,
        lessons,
        clubs,
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    portal_url: String,
    onboarding_complete: bool,
    show_teacher: bool,
    show_room: bool,
    use_24_hour_time: bool,
    show_weekends: bool,
    show_calendar: bool,
    show_clubs: bool,
    show_account_in_menu: bool,
    show_today_in_menu: bool,
    credentials_working: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            portal_url: String::new(),
            onboarding_complete: false,
            show_teacher: true,
            show_room: true,
            use_24_hour_time: true,
            show_weekends: false,
            show_calendar: true,
            show_clubs: true,
            show_account_in_menu: true,
            show_today_in_menu: true,
            credentials_working: false,
        }
    }
}
fn settings_path() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join("Library/Application Support/Schoolview")
        .join(SETTINGS_FILE)
}
fn load_settings() -> Settings {
    fs::read_to_string(settings_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}
fn save_settings(settings: &Settings) {
    let path = settings_path();
    let result = (|| {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let data = serde_json::to_string_pretty(settings).map_err(|error| error.to_string())?;
        fs::write(path, data).map_err(|error| error.to_string())
    })();
    if let Err(error) = result {
        notify("Schoolview", &format!("Could not save settings: {error}"));
    }
}
#[allow(dead_code)]
fn calendar_html(settings: &Settings) -> String {
    let prefs_json = serde_json::to_string(settings).unwrap_or_else(|_| "{}".into());
    r###"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><style>
:root{color-scheme:dark;font:13px -apple-system,BlinkMacSystemFont,"SF Pro Text",sans-serif;background:#17181d;color:#f5f5f7}*{box-sizing:border-box}body{margin:0;background:#17181d}.app{padding:18px 17px 15px}.top{display:flex;align-items:center;justify-content:space-between;margin-bottom:20px}.brand{display:flex;align-items:center;gap:9px;font-size:14px;font-weight:650}.logo{width:28px;height:28px;border-radius:9px;background:linear-gradient(145deg,#77c7ff,#6478d9);display:grid;place-items:center;color:#101521;font-weight:800}.status{font-size:11px;color:#8dd9a5;background:#20372b;padding:5px 8px;border-radius:20px}.datebar{display:flex;justify-content:space-between;align-items:center;margin-bottom:4px;color:#9b9da8;font-size:11px;text-transform:uppercase;letter-spacing:.08em}.day{font-size:25px;font-weight:720;letter-spacing:-.7px;margin:0}.nav{display:flex;gap:7px}.nav button,.today{border:1px solid #3b3d46;background:#24262d;color:#e9eaf0;border-radius:9px;height:31px;min-width:32px;cursor:pointer}.nav button:hover,.today:hover{background:#343741}.today{padding:0 10px;font-size:11px}.days{display:flex;gap:5px;margin:17px 0 19px}.daybtn{flex:1;border:1px solid transparent;background:transparent;color:#888b97;border-radius:10px;padding:8px 0;cursor:pointer}.daybtn b{display:block;color:#e7e8ec;font-size:13px;margin-top:4px}.daybtn.active{background:#303644;border-color:#4b668a;color:#a9d4ff}.daybtn.active b{color:#fff}.summary{display:flex;justify-content:space-between;align-items:center;margin-bottom:11px}.summary strong{font-size:13px}.muted{color:#8e919d;font-size:11px}.lessons{display:flex;flex-direction:column;gap:9px}.lesson{display:grid;grid-template-columns:58px 3px 1fr;gap:10px;padding:12px 11px;background:#24262e;border:1px solid #333640;border-radius:12px;min-height:77px}.time{font-size:11px;color:#aeb1bd;line-height:1.5}.stripe{border-radius:4px;background:#78baff}.subject{font-size:13px;font-weight:650;margin:1px 0 7px}.meta{display:flex;gap:10px;flex-wrap:wrap;color:#9b9eaa;font-size:10px}.tag{font-size:10px;color:#a8d4ff;background:#27384a;border-radius:5px;padding:3px 6px}.empty{border:1px dashed #41444e;border-radius:13px;padding:30px 15px;text-align:center;color:#a2a5b0}.empty .symbol{font-size:25px;margin-bottom:9px}.footer{border-top:1px solid #30323a;margin-top:17px;padding-top:12px;display:flex;justify-content:space-between;align-items:center;color:#888b96;font-size:10px}.footbtn{background:none;border:0;color:#a9ceff;cursor:pointer;font:inherit}.error{color:#ff9999}
</style></head><body><div class="app"><div class="top"><div class="brand"><div class="logo">S</div>Schoolview</div><div class="status" id="status">Connecting</div></div><div class="datebar"><span id="month">THIS WEEK</span><button class="today" onclick="goToday()">Today</button></div><div style="display:flex;justify-content:space-between;align-items:center"><h1 class="day" id="heading">Loading timetable</h1><div class="nav"><button onclick="move(-1)" aria-label="Previous day">‹</button><button onclick="move(1)" aria-label="Next day">›</button></div></div><div class="days" id="days"></div><div class="summary"><strong id="count">Your lessons</strong><span class="muted" id="range"></span></div><div class="lessons" id="lessons"><div class="empty"><div class="symbol">◷</div>Loading your school timetable…</div></div><div class="footer"><span id="updated">School timetable</span><div><button class="footbtn" onclick="send('refresh')">↻ Refresh</button><span style="padding:0 7px;color:#454751">·</span><button class="footbtn" onclick="send('open-settings')">Preferences</button></div></div></div><script>
const prefs=%PREFS%;let data={lessons:[],student:null};let selected=new Date();selected.setHours(0,0,0,0);let today=new Date();today.setHours(0,0,0,0);const fmt=(d,o)=>new Intl.DateTimeFormat('en-GB',o).format(d);const timeFmt=d=>fmt(d,prefs.use_24_hour_time?{hour:'2-digit',minute:'2-digit',hourCycle:'h23'}:{hour:'numeric',minute:'2-digit',hour12:true});function key(d){return [d.getFullYear(),String(d.getMonth()+1).padStart(2,'0'),String(d.getDate()).padStart(2,'0')].join('-')}function send(v){window.ipc.postMessage(v)}function move(n){selected.setDate(selected.getDate()+n);render()}function goToday(){selected=new Date(today);render()}function render(){document.getElementById('heading').textContent=fmt(selected,{weekday:'long',day:'numeric'});document.getElementById('month').textContent=fmt(selected,{month:'long',year:'numeric'});let strip=document.getElementById('days');strip.innerHTML='';let monday=new Date(selected);monday.setDate(monday.getDate()-(monday.getDay()+6)%7);for(let i=0;i<(prefs.show_weekends?7:5);i++){let d=new Date(monday);d.setDate(monday.getDate()+i);let b=document.createElement('button');b.className='daybtn'+(key(d)===key(selected)?' active':'');b.innerHTML=fmt(d,{weekday:'short'})+'<b>'+d.getDate()+'</b>';b.onclick=()=>{selected=d;render()};strip.appendChild(b)}let lessons=data.lessons.filter(x=>x.date===key(selected)).sort((a,b)=>a.start.localeCompare(b.start));document.getElementById('count').textContent=lessons.length?`${lessons.length} ${lessons.length===1?'lesson':'lessons'}`:'Your timetable';document.getElementById('range').textContent=lessons.length?'DAILY SCHEDULE':'';let list=document.getElementById('lessons');list.innerHTML='';if(!lessons.length){list.innerHTML='<div class="empty"><div class="symbol">☼</div><b>No lessons scheduled</b><div style="margin-top:6px;font-size:11px">Enjoy the free time. Check another day using the arrows.</div></div>';return}for(let l of lessons){let el=document.createElement('div');el.className='lesson';let start=new Date(l.start),end=new Date(l.end);el.innerHTML=`<div class="time">${timeFmt(start)}<br>${timeFmt(end)}</div><div class="stripe"></div><div><div class="subject"></div><div class="meta"></div></div>`;el.querySelector('.subject').textContent=l.subject;let meta=el.querySelector('.meta');for(let v of [l.period,prefs.show_room?l.room:'',prefs.show_teacher?l.teacher:''])if(v){let s=document.createElement('span');s.textContent=v;meta.appendChild(s)}list.appendChild(el)}}function setPrefs(p){Object.assign(prefs,p);render()}function update(d){data=d;document.getElementById('status').textContent='Connected';document.getElementById('updated').textContent='Synced just now';render()}function fail(e){document.getElementById('status').textContent='Offline';document.getElementById('status').style.color='#ff9999';document.getElementById('lessons').innerHTML='<div class="empty error"></div>';document.querySelector('.empty').textContent=e}render();</script></body></html>"###.replace("%PREFS%", &prefs_json)
}

#[allow(dead_code)]
fn settings_html(settings: &Settings, student: Option<&StudentInfo>) -> String {
    let student_json = student.map(|s| json!({"name":s.full_name,"email":s.email,"year":s.year_group,"form":s.form,"house":s.academic_house,"school":s.school})).unwrap_or(Value::Null);
    let settings_json = serde_json::to_string(settings).unwrap_or_else(|_| "{}".into());
    let student_json = student_json.to_string();
    r###"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><style>
:root{{color-scheme:dark;font:13px -apple-system,BlinkMacSystemFont,"SF Pro Text",sans-serif;background:#202126;color:#f4f4f6}}*{{box-sizing:border-box}}body{{margin:0;background:#202126}}.window{{display:flex;min-height:490px}}aside{{width:158px;background:#25262c;border-right:1px solid #3a3b42;padding:20px 12px}}.brand{{font-weight:700;font-size:15px;padding:3px 9px 23px}}.nav{{display:flex;flex-direction:column;gap:5px}}.nav button{{display:flex;align-items:center;gap:10px;text-align:left;padding:10px 11px;border:0;border-radius:8px;background:none;color:#a8aab4;font:inherit;cursor:pointer}}.nav button.active{{background:#3b3d44;color:#fff}}.nav .ico{{width:17px;text-align:center;font-size:15px}}main{{padding:25px 27px;flex:1;min-width:0}}h1{{font-size:21px;margin:0 0 5px;letter-spacing:-.3px}}.sub{{color:#999ca7;font-size:11px;margin-bottom:23px}}.panel{{display:none}}.panel.active{{display:block}}.group{{border:1px solid #3c3e46;border-radius:11px;overflow:hidden;margin-bottom:14px}}.row{{display:flex;justify-content:space-between;align-items:center;padding:13px 14px;border-bottom:1px solid #3b3d44;gap:15px}}.row:last-child{{border:0}}.label{{font-weight:600}}.desc{{color:#9699a4;font-size:11px;margin-top:4px;line-height:1.4}}.switch{{appearance:none;width:34px;height:20px;border-radius:20px;background:#555862;position:relative;cursor:pointer;flex:none}}.switch:checked{{background:#3988d8}}.switch:after{{content:"";position:absolute;width:16px;height:16px;left:2px;top:2px;border-radius:50%;background:white;transition:.15s}}.switch:checked:after{{left:16px}}.action{{background:#343740;border:1px solid #4b4e59;color:#f4f4f6;border-radius:8px;padding:8px 11px;cursor:pointer;font:inherit}}.action.primary{{background:#347fca;border-color:#347fca}}.value{{color:#aeb1bd;font-size:11px;text-align:right;max-width:180px;overflow-wrap:anywhere}}.profile{{display:flex;gap:13px;align-items:center;margin-bottom:17px}}.avatar{{width:42px;height:42px;border-radius:13px;background:#354d69;color:#b9ddff;display:grid;place-items:center;font-size:19px}}.name{{font-weight:700;font-size:15px}}.muted{{color:#9a9da8;font-size:11px;margin-top:4px}}.foot{{font-size:10px;color:#777b86;margin-top:20px}}.version{{font-size:28px;font-weight:750;letter-spacing:-1px;margin:20px 0 4px}}.pill{{background:#253e30;color:#9cddb0;border-radius:20px;padding:4px 8px;font-size:10px}}
</style></head><body><div class="window"><aside><div class="brand">Schoolview</div><div class="nav"><button class="active" data-tab="general"><span class="ico">⚙</span>Settings</button><button data-tab="account"><span class="ico">◉</span>Account</button><button data-tab="about"><span class="ico">ⓘ</span>About</button></div><div class="foot">School portal companion</div></aside><main><section class="panel active" id="general"><h1>Settings</h1><div class="sub">Personalise your timetable and menu-bar experience.</div><div class="group"><div class="row"><div><div class="label">Show teacher names</div><div class="desc">Display the teacher on each lesson card</div></div><input class="switch" type="checkbox" id="show_teacher"></div><div class="row"><div><div class="label">Show room locations</div><div class="desc">Display classroom information</div></div><input class="switch" type="checkbox" id="show_room"></div><div class="row"><div><div class="label">24-hour time</div><div class="desc">Use 14:30 instead of 2:30 PM</div></div><input class="switch" type="checkbox" id="use_24_hour_time"></div><div class="row"><div><div class="label">Show weekends</div><div class="desc">Include Saturday and Sunday in the day strip</div></div><input class="switch" type="checkbox" id="show_weekends"></div></div><div class="row" style="padding-left:0;padding-right:0"><div><div class="label">Portal credentials</div><div class="desc">Stored securely in your macOS Keychain</div></div><button class="action" onclick="send('edit-credentials')">Edit credentials…</button></div><div class="foot">Changes are saved automatically.</div></section><section class="panel" id="account"><h1>Account information</h1><div class="sub">Your portal profile and connection.</div><div class="profile"><div class="avatar">◉</div><div><div class="name" id="student-name">Not signed in</div><div class="muted" id="student-email">Add portal credentials to connect</div></div><span class="pill" id="connection">Not connected</span></div><div class="group" id="profile-fields"></div><div class="row" style="padding-left:0;padding-right:0"><div><div class="label">Portal account</div><div class="desc">Reconnect or update your saved sign-in details</div></div><button class="action" onclick="send('edit-credentials')">Manage account</button></div></section><section class="panel" id="about"><h1>About Schoolview</h1><div class="sub">A little companion for your school day.</div><div class="version">Schoolview</div><div class="muted">Version 0.8.1 · macOS</div><div style="margin-top:25px;color:#b7bac4;line-height:1.7">Schoolview brings your timetable into the macOS menu bar. Your credentials are stored in the macOS Keychain, and timetable data is retrieved directly from your configured portal.</div><div class="group" style="margin-top:22px"><div class="row"><span class="label">Application</span><span class="value">Schoolview</span></div><div class="row"><span class="label">Portal</span><span class="value">Configured portal</span></div><div class="row"><span class="label">Data storage</span><span class="value">Local settings · macOS Keychain</span></div></div></section></main></div><script>
const settings=%SETTINGS%;const student=%STUDENT%;function send(x){window.ipc.postMessage(x)}document.querySelectorAll('.nav button').forEach(b=>b.onclick=()=>{document.querySelectorAll('.nav button').forEach(x=>x.classList.toggle('active',x===b));document.querySelectorAll('.panel').forEach(x=>x.classList.toggle('active',x.id===b.dataset.tab))});for(let k of ['show_teacher','show_room','use_24_hour_time','show_weekends']){let e=document.getElementById(k);e.checked=!!settings[k];e.onchange=()=>send('setting:'+k+':'+e.checked)}function updateAccount(student){if(!student)return;document.getElementById('student-name').textContent=student.name;document.getElementById('student-email').textContent=student.email;document.getElementById('connection').textContent='Connected';let f=document.getElementById('profile-fields');f.innerHTML='';for(let [k,v] of [['Year group',student.year],['Form',student.form],['Academic house',student.house],['School',student.school]]){let r=document.createElement('div');r.className='row';let a=document.createElement('span');a.className='label';a.textContent=k;let b=document.createElement('span');b.className='value';b.textContent=v;r.append(a,b);f.appendChild(r)}}if(student)updateAccount(student);
</script></body></html>"###
        .replace("%SETTINGS%", &settings_json)
        .replace("%STUDENT%", &student_json)
        .replace("{{", "{").replace("}}", "}")
}

fn rewards_payload(rewards: Option<&[PupilReward]>) -> Value {
    rewards
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    json!({
                        "date": item.date,
                        "teacher": item.teacher,
                        "notes": item.notes,
                        "reason": item.reason,
                        "subject": item.subject
                    })
                })
                .collect::<Vec<_>>()
        })
        .map(Value::Array)
        .unwrap_or(Value::Null)
}

fn attendance_payload(attendance: Option<&AttendanceSummary>) -> Value {
    attendance
        .map(|summary| {
            json!({
                "total_marks": summary.total_marks,
                "absent_marks": summary.absent_marks
            })
        })
        .unwrap_or(Value::Null)
}

fn student_payload(student: &StudentInfo) -> Value {
    json!({
        "name": student.full_name,
        "email": student.email,
        "year": student.year_group,
        "form": student.form,
        "house": student.academic_house,
        "school": student.school,
        "portrait": student.portrait,
        "rewards": rewards_payload(student.rewards.as_deref()),
        "attendance": attendance_payload(student.attendance.as_ref())
    })
}

fn student_menu_payload(student: &StudentInfo) -> Value {
    json!({
        "name": student.full_name,
        "portrait": student.portrait,
        "rewards": rewards_payload(student.rewards.as_deref()),
        "attendance": attendance_payload(student.attendance.as_ref())
    })
}

fn unified_settings_html(settings: &Settings, student: Option<&StudentInfo>) -> String {
    let settings_json = serde_json::to_string(settings).unwrap_or_else(|_| "{}".into());
    let student_json = student
        .map(student_payload)
        .unwrap_or(Value::Null)
        .to_string();
    format!(r#"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><style>
:root{{color-scheme:light dark;font:13px -apple-system,BlinkMacSystemFont,"SF Pro Text",sans-serif;background:Canvas;color:CanvasText}}
*{{box-sizing:border-box}}body{{margin:0;background:Canvas}}main{{max-width:580px;margin:0 auto;padding:24px 28px}}
h1{{font-size:20px;font-weight:600;letter-spacing:-.2px;margin:0 0 4px}}h2{{font-size:13px;font-weight:600;margin:22px 0 8px}}
.subtitle,.muted{{color:GrayText}}.subtitle{{font-size:12px;margin-bottom:18px}}.group{{border:1px solid color-mix(in srgb, CanvasText 13%, transparent);border-radius:8px;overflow:hidden}}
.row{{display:flex;align-items:center;justify-content:space-between;gap:14px;padding:9px 12px;border-bottom:1px solid color-mix(in srgb, CanvasText 10%, transparent);min-height:46px}}.row:last-child{{border-bottom:0}}
.label{{font-weight:500;display:block}}.desc{{display:block;font-size:11px;color:GrayText;margin-top:2px}}input[type=checkbox]{{appearance:auto;width:14px;height:14px;accent-color:Highlight;flex:none}}
button{{appearance:auto;font:inherit;padding:5px 10px;border:1px solid color-mix(in srgb, CanvasText 18%, transparent);border-radius:6px;background:ButtonFace;color:ButtonText;cursor:pointer}}
.profile{{display:flex;align-items:center;gap:11px;padding:11px 12px}}.avatar{{width:38px;height:38px;border-radius:50%;display:grid;place-items:center;overflow:hidden;background:color-mix(in srgb, CanvasText 7%, Canvas);color:GrayText;font-size:16px;flex:none}}.avatar img{{width:100%;height:100%;object-fit:cover;display:none}}.name{{font-weight:600}}.muted{{font-size:11px;margin-top:3px}}.value{{color:GrayText;text-align:right;font-size:12px;max-width:260px;overflow-wrap:anywhere}}.rewards-row{{align-items:flex-start;flex-direction:column;gap:6px}}.reward-list{{display:flex;flex-direction:column;gap:0;text-align:left;width:100%;max-height:260px;overflow:auto}}.reward-item{{padding:8px 0;border-top:1px solid color-mix(in srgb, CanvasText 10%, transparent)}}.reward-top{{display:flex;align-items:baseline;justify-content:space-between;gap:10px;font-weight:500}}.reward-points{{color:GrayText;font-size:12px;white-space:nowrap}}.reward-note{{font-size:12px;line-height:1.4;margin-top:3px}}.reward-meta{{color:GrayText;font-size:11px;margin-top:3px}}
.about{{padding:11px 12px;line-height:1.5;color:GrayText}}footer{{margin-top:15px;color:GrayText;font-size:11px}}
</style></head><body><main>
<h1>Schoolview</h1><div class="subtitle">BETA · Your school timetable, right from the menu bar.</div>
<h2>Portal</h2><div class="group"><div class="row"><span><span class="label">Portal URL</span><span class="desc" id="portal-url-label">Not set</span></span><button onclick="send('edit-portal-url')">Set portal URL…</button></div></div>
<h2>Timetable</h2><div class="group">
<label class="row"><span><span class="label">Show teacher names</span><span class="desc">Include teachers in the timetable</span></span><input type="checkbox" id="show_teacher"></label>
<label class="row"><span><span class="label">Show room locations</span><span class="desc">Include rooms in the timetable</span></span><input type="checkbox" id="show_room"></label>
<label class="row"><span><span class="label">24-hour time</span><span class="desc">Display times as 14:30</span></span><input type="checkbox" id="use_24_hour_time"></label>
<label class="row"><span><span class="label">Show weekends</span><span class="desc">Include weekends when navigating the timetable</span></span><input type="checkbox" id="show_weekends"></label>
<label class="row"><span><span class="label">Show calendar and timetable</span><span class="desc">Show day navigation and lesson list</span></span><input type="checkbox" id="show_calendar"></label>
<label class="row"><span><span class="label">Show clubs</span><span class="desc">Include co-curricular events in the menu bar</span></span><input type="checkbox" id="show_clubs"></label>
</div>
<h2>School account</h2><div class="group">
<div class="profile"><div class="avatar"><span id="avatar-placeholder">◉</span><img id="student-portrait" alt=""></div><div><div class="name" id="student-name">Not signed in</div><div class="muted" id="student-email">Add a portal URL and credentials in Settings to connect</div><div class="muted" id="connection-status">Not signed in</div></div></div>
<div class="row"><span><span class="label">Credentials</span><span class="desc">Stored securely in your macOS Keychain</span></span><button onclick="send('edit-credentials')">Edit credentials…</button></div>
<div id="profile-fields"></div><div class="row rewards-row"><span class="label">House points</span><div class="reward-list" id="reward-fields">Not available</div></div></div>
<h2>Privacy &amp; legal</h2><div class="group"><div class="about"><strong>Schoolview Beta</strong> is an independent app, not approved or endorsed by any school or portal operator. Use at your own risk; verify important records in the portal.</div>
<div class="about">Credentials are stored in macOS Keychain. Your sign-in details and requested records are sent directly to your configured HTTPS portal. Schoolview does not collect analytics. Update checks, when enabled, contact the configured feed and may disclose your network address and app/OS version.</div>
<div class="about">Preferences are stored locally. No support or legal contact has been provided for this beta.</div>
<div class="row"><span class="label">Version</span><span class="value">0.9.0 Beta · macOS</span></div></div>
<footer>Changes are saved automatically.</footer></main><script>
const settings=%SETTINGS%;const student=%STUDENT%;function send(x){{window.ipc.postMessage(x)}}
document.getElementById('portal-url-label').textContent=settings.portal_url||'Not set';
function updatePortalUrl(value){{settings.portal_url=value;document.getElementById('portal-url-label').textContent=value||'Not set'}}
function setConnectionStatus(value){{document.getElementById('connection-status').textContent=value;if(value!=='Connected'){{document.getElementById('student-name').textContent='Not signed in';if(value!=='Not signed in')document.getElementById('student-email').textContent=value}}}}
function openLegal(){{const button=document.querySelector('[data-tab="about"]');button.click()}}
for(const key of ['show_teacher','show_room','use_24_hour_time','show_weekends','show_calendar','show_clubs']){{const e=document.getElementById(key);e.checked=!!settings[key];e.onchange=()=>send('setting:'+key+':'+e.checked)}}
function updateAccount(value){{const name=document.getElementById('student-name'),email=document.getElementById('student-email'),portrait=document.getElementById('student-portrait'),placeholder=document.getElementById('avatar-placeholder');if(!value){{name.textContent='Not signed in';email.textContent='Add a portal URL and credentials in Settings to connect';portrait.removeAttribute('src');portrait.style.display='none';placeholder.style.display='block';document.getElementById('profile-fields').innerHTML='';document.getElementById('reward-fields').textContent='Not available';setConnectionStatus('Not signed in');return}}name.textContent=value.name;email.textContent=value.email;setConnectionStatus('Connected');if(value.portrait){{portrait.src=value.portrait;portrait.style.display='block';placeholder.style.display='none'}}const fields=document.getElementById('profile-fields');fields.innerHTML='';for(const [label,text] of [['Year group',value.year],['Form',value.form],['Academic house',value.house],['School',value.school]]){{const row=document.createElement('div');row.className='row';const fieldName=document.createElement('span');fieldName.className='label';fieldName.textContent=label;const detail=document.createElement('span');detail.className='value';detail.textContent=text;row.append(fieldName,detail);fields.append(row)}}const rewards=document.getElementById('reward-fields');rewards.innerHTML='';if(value.rewards&&value.rewards.length){{for(const reward of value.rewards){{const item=document.createElement('div');item.className='reward-item';const top=document.createElement('div');top.className='reward-top';const reason=document.createElement('span');reason.textContent=reward.reason||'House point';const points=document.createElement('span');points.className='reward-points';points.textContent='1 pt';top.append(reason,points);item.append(top);if(reward.notes){{const note=document.createElement('div');note.className='reward-note';note.textContent=reward.notes;item.append(note)}}const date=reward.date?new Date(reward.date):null;const dateText=date&&!Number.isNaN(date.getTime())?new Intl.DateTimeFormat('en-GB',{{day:'numeric',month:'short',year:'numeric'}}).format(date):'';const meta=[dateText,reward.teacher,reward.subject].filter(Boolean).join(' · ');if(meta){{const details=document.createElement('div');details.className='reward-meta';details.textContent=meta;item.append(details)}}rewards.append(item)}}}}else rewards.textContent='No rewards recorded'}}
if(student)updateAccount(student);
</script></body></html>"#)
        .replace("%SETTINGS%", &settings_json)
        .replace("%STUDENT%", &student_json)
}

fn onboarding_html(settings: &Settings) -> String {
    let portal_json = serde_json::to_string(&settings.portal_url).unwrap_or_else(|_| "\"\"".into());
    r###"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><style>
:root{color-scheme:light dark;font:15px -apple-system,BlinkMacSystemFont,"SF Pro Text",sans-serif;color:CanvasText;background:Canvas}
*{box-sizing:border-box}html,body{height:100%;margin:0}body{overflow:hidden;background:radial-gradient(ellipse at 50% 42%,color-mix(in srgb,#7ab7ff 13%,Canvas),Canvas 68%)}
.arcs{position:fixed;inset:0;pointer-events:none;overflow:hidden;mask-image:radial-gradient(ellipse at center,#000 22%,transparent 77%)}
.arc{position:absolute;width:min(78vw,1000px);aspect-ratio:1;border:1px solid color-mix(in srgb,#438fe8 25%,transparent);border-radius:50%;left:50%;top:43%;transform:translate(-50%,-50%);animation:orbit 32s linear infinite}
.arc:before{content:"";position:absolute;inset:8%;border:1px solid color-mix(in srgb,#5fc7d8 22%,transparent);border-radius:50%;border-top-color:transparent;border-left-color:transparent}
.arc.two{width:min(62vw,790px);animation-duration:26s;animation-direction:reverse;opacity:.72}
.arc.three{width:min(46vw,590px);animation-duration:21s;opacity:.6}
.arc svg{position:absolute;inset:-1px;width:calc(100% + 2px);height:calc(100% + 2px);overflow:visible}
.arc path{fill:none;stroke:url(#glow);stroke-width:1.6;stroke-linecap:round;stroke-dasharray:20 690;animation:travel 9s linear infinite}
.arc.two path{animation-duration:12s;animation-delay:-4s}.arc.three path{animation-duration:15s;animation-delay:-8s}
@keyframes orbit{to{rotate:360deg}}@keyframes travel{to{stroke-dashoffset:-710}}
.shell{position:relative;z-index:1;min-height:100%;display:flex;flex-direction:column;padding:30px clamp(24px,6vw,84px) 25px}
.top{display:flex;justify-content:space-between;align-items:center}.brand{font-weight:650;letter-spacing:-.25px}.beta{font-size:11px;color:color-mix(in srgb,CanvasText 66%,transparent);border:1px solid color-mix(in srgb,CanvasText 17%,transparent);border-radius:99px;padding:5px 9px}
main{width:min(660px,100%);margin:auto;min-height:440px;display:grid;align-items:center}.page{grid-area:1/1;opacity:0;transform:translateY(12px) scale(.99);pointer-events:none;transition:opacity .32s ease,transform .32s ease}.page.active{opacity:1;transform:none;pointer-events:auto}
.eyebrow{font-size:12px;letter-spacing:.11em;text-transform:uppercase;color:color-mix(in srgb,CanvasText 56%,transparent);margin:0 0 15px}
h1{font-size:clamp(34px,5vw,56px);line-height:1.03;letter-spacing:-1.7px;font-weight:650;margin:0 0 16px}
h2{font-size:clamp(27px,4vw,39px);line-height:1.1;letter-spacing:-.8px;font-weight:620;margin:0 0 14px}
.copy{font-size:16px;line-height:1.6;color:color-mix(in srgb,CanvasText 78%,transparent);max-width:570px}
.beta-note{margin-top:24px;padding:12px 14px;border:1px solid color-mix(in srgb,#e5a945 40%,transparent);border-radius:10px;background:color-mix(in srgb,#e5a945 9%,transparent);font-size:13px;line-height:1.5}
.portal{margin-top:24px;color:color-mix(in srgb,CanvasText 63%,transparent);font-size:13px;overflow-wrap:anywhere}
.actions{display:flex;gap:10px;align-items:center;margin-top:27px;flex-wrap:wrap}
button{font:inherit;cursor:pointer;border:0;border-radius:9px;padding:11px 17px;background:ButtonFace;color:ButtonText}
button.primary{background:#1674d1;color:white;font-weight:600;box-shadow:0 4px 16px #1674d12c}
button.primary:hover{background:#0868c5}button.secondary{border:1px solid color-mix(in srgb,CanvasText 18%,transparent);background:color-mix(in srgb,Canvas 75%,transparent)}
button.text{background:transparent;color:color-mix(in srgb,CanvasText 66%,transparent);padding-inline:9px}
.privacy-card{margin-top:18px;padding:17px 18px;border:1px solid color-mix(in srgb,CanvasText 13%,transparent);background:color-mix(in srgb,Canvas 75%,transparent);border-radius:13px;line-height:1.55;color:color-mix(in srgb,CanvasText 78%,transparent)}
.email-state{display:inline-block;padding:8px 11px;border-radius:8px;background:color-mix(in srgb,CanvasText 6%,Canvas);margin-top:10px;overflow-wrap:anywhere}
.tour-list{display:grid;grid-template-columns:repeat(3,1fr);gap:10px;margin-top:21px}
.tour-card{padding:15px;border:1px solid color-mix(in srgb,CanvasText 13%,transparent);border-radius:12px;background:color-mix(in srgb,Canvas 72%,transparent)}
.tour-icon{font-size:20px;margin-bottom:12px}.tour-card strong{display:block;font-size:14px}.tour-card p{font-size:12px;line-height:1.45;color:color-mix(in srgb,CanvasText 65%,transparent);margin:6px 0 0}
.bottom{display:flex;align-items:center;gap:12px;color:color-mix(in srgb,CanvasText 50%,transparent);font-size:11px}.track{height:2px;flex:1;background:color-mix(in srgb,CanvasText 12%,transparent);border-radius:2px;overflow:hidden}.track span{display:block;height:100%;background:#368bd8;width:12.5%;transition:width .25s ease}
@media(max-width:600px){.shell{padding:20px 24px}.tour-list{grid-template-columns:1fr}.tour-card{padding:10px 12px}.tour-icon{display:none}main{min-height:0}}
@media(prefers-reduced-motion:reduce){*,*:before,*:after{animation-duration:.01ms!important;transition-duration:.01ms!important}}
</style></head><body><div class="arcs"><div class="arc one"><svg viewBox="0 0 100 100"><defs><linearGradient id="glow"><stop stop-color="#348bea" stop-opacity="0"/><stop offset=".5" stop-color="#4ca8f5" stop-opacity=".85"/><stop offset="1" stop-color="#67d5cf" stop-opacity="0"/></linearGradient></defs><path d="M50 1a49 49 0 1 1 0 98a49 49 0 1 1 0-98"/></svg></div><div class="arc two"><svg viewBox="0 0 100 100"><path d="M50 1a49 49 0 1 1 0 98a49 49 0 1 1 0-98"/></svg></div><div class="arc three"><svg viewBox="0 0 100 100"><path d="M50 1a49 49 0 1 1 0 98a49 49 0 1 1 0-98"/></svg></div></div>
<div class="shell"><header class="top"><div class="brand">Schoolview</div><span class="beta">BETA</span></header>
<main>
<section class="page active" id="page-0"><div class="eyebrow">A calmer school day</div><h1>Welcome to<br>Schoolview.</h1><div class="copy">Your timetable, clubs, attendance, and rewards, in one quiet place on your Mac.</div><div class="beta-note"><strong>Beta software.</strong> Schoolview is unofficial, not endorsed by portal operators, and provided at your own risk.</div><div class="portal" id="portal-state"></div><div class="actions"><button class="primary" onclick="send('onboarding:portal')">Get started</button><button class="text" onclick="send('quit')">Quit</button></div></section>
<section class="page" id="page-1"><div class="eyebrow">First, your portal password</div><h2>Need to create one?</h2><div class="copy">On your school portal’s login page, press <strong>“Forgot your password?”</strong> and follow its instructions. Come back here when you have created a password.</div><div class="actions"><button class="secondary" onclick="send('onboarding:forgot')">Open portal login page</button><button class="primary" onclick="showPage(2)">I’m ready</button><button class="text" onclick="showPage(0)">Back</button></div></section>
<section class="page" id="page-2"><div class="eyebrow">Your information</div><h2>Private by design.</h2><div class="privacy-card">Schoolview stores your credentials in macOS Keychain and preferences on this Mac. Your email, password, and requested school records are sent directly to the portal you configure so it can sign you in and return your data. Schoolview does not collect analytics. Update checks, when enabled, contact the update feed and may reveal your network address and app/OS version.</div><div class="actions"><button class="primary" onclick="showPage(3)">Continue</button><button class="text" onclick="showPage(1)">Back</button></div></section>
<section class="page" id="page-3"><div class="eyebrow">Your account</div><h2>What’s your school email?</h2><div class="copy">We’ll use it to sign in to the portal. It is stored in your Mac’s Keychain.</div><div class="email-state" id="email-state">Not entered yet</div><div class="actions"><button class="primary" onclick="send('onboarding:email')">Enter school email…</button><button class="text" onclick="showPage(2)">Back</button></div></section>
<section class="page" id="page-4"><div class="eyebrow">Your account</div><h2>Enter the password<br>you just created.</h2><div class="copy">Your password is saved in macOS Keychain and sent directly to your configured portal over HTTPS when you sign in.</div><div class="actions"><button class="primary" onclick="send('onboarding:password')">Enter password…</button><button class="text" onclick="showPage(3)">Back</button></div></section>
<section class="page" id="page-5"><div class="eyebrow">A quick tour · 1 of 3</div><h2>Your day at a glance.</h2><div class="copy">Open the graduation-cap menu-bar icon for today’s timetable. Move between days with the arrows; clubs appear alongside lessons.</div><div class="tour-list"><div class="tour-card"><div class="tour-icon">◷</div><strong>Today’s schedule</strong><p>Lessons and clubs, in time order.</p></div><div class="tour-card"><div class="tour-icon">‹ ›</div><strong>Move through days</strong><p>Previous and next day navigation.</p></div><div class="tour-card"><div class="tour-icon">⚙</div><strong>Make it yours</strong><p>Settings for rooms, teachers, and weekends.</p></div></div><div class="actions"><button class="primary" onclick="showPage(6)">Next</button></div></section>
<section class="page" id="page-6"><div class="eyebrow">A quick tour · 2 of 3</div><h2>Keep track of the details.</h2><div class="copy">Attendance starts collapsed and counts every mark. House points expand to show each reward. Your profile and connection status live in Settings.</div><div class="actions"><button class="primary" onclick="showPage(7)">Next</button><button class="text" onclick="showPage(5)">Back</button></div></section>
<section class="page" id="page-7"><div class="eyebrow">A quick tour · 3 of 3</div><h2>You’re all set.</h2><div class="copy">Schoolview is ready. This is a beta, so please verify important school information in the portal itself.</div><div class="actions"><button class="primary" onclick="send('onboarding:finish')">Finish setup</button><button class="text" onclick="showPage(6)">Back</button></div></section>
</main><footer class="bottom"><span id="step-label">Welcome</span><div class="track"><span id="progress"></span></div><span>Schoolview Beta</span></footer></div>
<script>
const portal=%PORTAL%;function send(value){window.ipc.postMessage(value)}
function showPage(index){document.querySelectorAll('.page').forEach((page,i)=>page.classList.toggle('active',i===index));document.getElementById('progress').style.width=((index+1)*12.5)+'%';document.getElementById('step-label').textContent=index===0?'Welcome':index<3?'Get ready':index<5?'Account setup':'Quick tour'}
function onboardingSetPortal(value){document.getElementById('portal-state').textContent=value?'Portal: '+value:'Portal URL not set';showPage(1)}
function onboardingSetEmail(value){document.getElementById('email-state').textContent=value;showPage(4)}
document.getElementById('portal-state').textContent=portal?'Portal: '+portal:'Your portal URL will be set up next.';
</script></body></html>"###.replace("%PORTAL%", &portal_json)
}

fn calendar_popover_html(settings: &Settings, student: Option<&StudentInfo>) -> String {
    let settings_json = serde_json::to_string(settings).unwrap_or_else(|_| "{}".into());
    let initial_status = if settings.portal_url.is_empty() {
        "Portal URL needed — open Settings to get started."
    } else {
        "Not signed in — add portal credentials in Settings."
    };
    let status_json =
        serde_json::to_string(initial_status).unwrap_or_else(|_| "\"Not signed in\"".into());
    let student_json = student
        .map(student_menu_payload)
        .unwrap_or(Value::Null)
        .to_string();
    format!(r#"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><style>
:root{{color-scheme:light dark;font:13px -apple-system,BlinkMacSystemFont,"SF Pro Text",sans-serif;color:CanvasText}}
*{{box-sizing:border-box}}html,body{{margin:0;width:100%;height:100%;background:transparent}}body{{padding:5px}}
.popover{{height:100%;padding:12px 14px 9px;border:1px solid color-mix(in srgb, CanvasText 12%, transparent);border-radius:12px;background:color-mix(in srgb, Canvas 94%, transparent);backdrop-filter:blur(14px);box-shadow:0 5px 18px #0002;display:flex;flex-direction:column;overflow:hidden}}
.top{{display:flex;align-items:center;justify-content:space-between;margin-bottom:10px}}.brand{{font-size:13px;font-weight:600}}.person{{display:flex;align-items:center;gap:6px;min-width:0}}.avatar{{width:24px;height:24px;border-radius:50%;background:color-mix(in srgb, CanvasText 7%, Canvas);display:grid;place-items:center;overflow:hidden;color:GrayText;font-weight:600}}.avatar img{{width:100%;height:100%;object-fit:cover;display:none}}.student{{font-size:11px;color:GrayText;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;max-width:125px}}
.daybar{{display:grid;grid-template-columns:30px minmax(0,1fr) 30px;align-items:center;margin-bottom:13px}}button{{appearance:none;font:inherit;color:inherit;cursor:pointer}}.day-button{{width:28px;height:28px;border:0;border-radius:6px;background:transparent;color:GrayText;font-size:19px;line-height:1}}.day-button:hover{{background:color-mix(in srgb, CanvasText 8%, transparent);color:CanvasText}}.day-title{{font-size:16px;font-weight:600;text-align:center}}
.calendar-section{{display:flex;flex:1;min-height:80px;flex-direction:column}}.calendar-section[hidden]{{display:none}}.schedule-head{{display:flex;align-items:baseline;justify-content:space-between;margin:0 1px 5px}}.schedule-title{{font-size:13px;font-weight:600}}.lesson-count{{font-size:11px;color:GrayText}}.schedule{{flex:1;min-height:45px;overflow:auto;display:flex;flex-direction:column;padding:0 1px 3px}}
.lesson{{display:grid;grid-template-columns:48px minmax(0,1fr);gap:8px;padding:8px 2px;border-bottom:1px solid color-mix(in srgb, CanvasText 10%, transparent)}}.time{{font-size:11px;line-height:1.45;color:GrayText;white-space:pre-line}}.lesson-title{{font-size:13px;font-weight:500;line-height:1.3;margin:0 0 3px}}.detail{{display:flex;gap:7px;flex-wrap:wrap;font-size:11px;color:GrayText}}.empty{{flex:1;min-height:90px;display:flex;align-items:center;justify-content:center;text-align:center;padding:16px;color:GrayText}}.empty-icon{{font-size:18px;margin-bottom:5px}}.empty strong{{display:block;color:CanvasText;font-weight:500;font-size:12px}}.empty span{{font-size:11px;display:block;margin-top:3px}}
.club-label{{color:LinkText;font-weight:600}}
.attendance{{border-top:1px solid color-mix(in srgb, CanvasText 10%, transparent);padding:4px 0 8px}}.attendance-toggle{{display:flex;align-items:center;gap:8px;width:100%;padding:5px 2px;border:0;background:transparent;text-align:left}}.attendance-toggle:hover{{background:color-mix(in srgb, CanvasText 5%, transparent)}}.attendance-title{{font-size:15px;font-weight:650;color:#159eb2}}.attendance-summary{{margin-left:auto;color:GrayText;font-size:11px}}.attendance-chevron{{color:GrayText;font-size:13px}}.attendance-content[hidden]{{display:none}}.attendance-divider{{height:1px;background:color-mix(in srgb, Highlight 75%, CanvasText);margin:7px 0 9px}}.attendance-subtitle{{max-width:260px;margin:0 auto 10px;text-align:center;font-size:12px;line-height:1.35;color:color-mix(in srgb, CanvasText 82%, GrayText)}}.attendance-chart{{position:relative;width:148px;height:148px;margin:0 auto 9px;border-radius:50%;display:grid;place-items:center;background:conic-gradient(#0bb99f 0 var(--present,100%),#ff8a36 var(--present,100%) 100%)}}.attendance-chart::after{{content:"";position:absolute;inset:24px;border-radius:50%;background:Canvas}}.attendance-chart[hidden],.attendance-legend[hidden]{{display:none}}.attendance-center{{position:relative;z-index:1;display:flex;flex-direction:column;align-items:center;line-height:1.1}}.attendance-percent{{font-size:24px;font-weight:500;letter-spacing:-.4px}}.attendance-present{{font-size:17px}}.attendance-legend{{display:flex;justify-content:center;align-items:center;gap:13px;font-size:11px}}.attendance-legend-item{{display:inline-flex;align-items:center;gap:5px;white-space:nowrap}}.attendance-swatch{{width:11px;height:11px;display:inline-block;background:#0bb99f}}.attendance-swatch.absent{{background:#ff8a36}}.attendance-detail{{margin-top:6px;text-align:center;color:GrayText;font-size:10px}}
.reward-section{{border-top:1px solid color-mix(in srgb, CanvasText 10%, transparent)}}.reward-toggle{{display:flex;align-items:center;gap:8px;width:100%;padding:8px 2px;border:0;background:transparent;text-align:left;font-size:12px;font-weight:600}}.reward-toggle:hover{{background:color-mix(in srgb, CanvasText 5%, transparent)}}.reward-total{{margin-left:auto;color:GrayText;font-size:11px;font-weight:400}}.reward-chevron,.attendance-chevron{{color:GrayText;font-size:13px;transition:transform .15s}}.reward-toggle[aria-expanded="true"] .reward-chevron,.attendance-toggle[aria-expanded="false"] .attendance-chevron{{transform:rotate(180deg)}}.reward-list{{max-height:110px;overflow:auto;padding:0 2px 4px}}.reward-list[hidden]{{display:none}}.menu-reward{{padding:7px 0;border-top:1px solid color-mix(in srgb, CanvasText 8%, transparent)}}.menu-reward-top{{display:flex;justify-content:space-between;gap:8px;font-size:11px;font-weight:500}}.menu-reward-points{{color:GrayText;white-space:nowrap}}.menu-reward-note,.menu-reward-meta{{font-size:10px;line-height:1.35;margin-top:2px}}.menu-reward-meta{{color:GrayText}}
.footer{{display:flex;align-items:center;justify-content:space-between;border-top:1px solid color-mix(in srgb, CanvasText 10%, transparent);padding-top:6px;margin-top:5px;color:GrayText;font-size:11px}}.footer-actions{{display:flex;gap:2px}}.footer .icon-button{{width:24px;height:24px;border:0;border-radius:5px;background:transparent;color:GrayText;font-size:15px;line-height:1}}.footer .icon-button:hover{{background:color-mix(in srgb, CanvasText 8%, transparent);color:CanvasText}}
</style></head><body><main class="popover">
<header class="top"><div class="brand">Schoolview</div><div class="person"><div class="avatar"><span id="avatar-fallback">S</span><img id="portrait" alt=""></div><div class="student" id="student-name">School timetable</div></div></header>
<section class="calendar-section" id="calendar-section"><div class="daybar"><button class="day-button" onclick="moveDay(-1)" aria-label="Previous day">‹</button><div class="day-title" id="day-title"></div><button class="day-button" onclick="moveDay(1)" aria-label="Next day">›</button></div>
<div class="schedule-head"><div class="schedule-title">Timetable</div><div class="lesson-count" id="lesson-count"></div></div><section class="schedule" id="schedule"></section></section>
<section class="attendance" aria-label="Attendance"><button class="attendance-toggle" id="attendance-toggle" onclick="toggleAttendance()" aria-expanded="false"><span class="attendance-title">Attendance</span><span class="attendance-summary" id="attendance-summary">Not available</span><span class="attendance-chevron" aria-hidden="true">⌃</span></button><div class="attendance-content" id="attendance-content" hidden><div class="attendance-divider"></div><div class="attendance-subtitle">Attendance for the current academic year</div><div class="attendance-chart" id="attendance-chart" hidden><span class="attendance-center"><strong class="attendance-percent" id="present-percent"></strong><span class="attendance-present">Present</span></span></div><div class="attendance-legend" id="attendance-legend" hidden><span class="attendance-legend-item"><i class="attendance-swatch"></i>Present</span><span class="attendance-legend-item"><i class="attendance-swatch absent"></i>Authorised Absence</span></div><div class="attendance-detail" id="attendance-detail">Attendance unavailable</div></div></section>
<section class="reward-section"><button class="reward-toggle" id="reward-toggle" onclick="toggleRewards()" aria-expanded="false"><span>House points</span><span class="reward-total" id="reward-total">Not available</span><span class="reward-chevron" aria-hidden="true">⌄</span></button><div class="reward-list" id="reward-list" hidden></div></section>
<footer class="footer"><span id="sync-status"></span><div class="footer-actions"><button class="icon-button" onclick="send('refresh')" title="Refresh timetable" aria-label="Refresh timetable">↻</button><button class="icon-button" onclick="send('open-settings')" title="Settings" aria-label="Settings">⚙</button></div></footer>
</main><script>
const prefs=%PREFS%;let student=%STUDENT%;let timetable={{lessons:[],clubs:[]}};let selected=new Date();selected.setHours(0,0,0,0);const fmt=(date,options)=>new Intl.DateTimeFormat('en-GB',options).format(date);const key=date=>[date.getFullYear(),String(date.getMonth()+1).padStart(2,'0'),String(date.getDate()).padStart(2,'0')].join('-');const send=value=>window.ipc.postMessage(value);document.getElementById('sync-status').textContent=%STATUS%;
function moveDay(amount){{selected=new Date(selected);do{{selected.setDate(selected.getDate()+amount)}}while(!prefs.show_weekends&&(selected.getDay()===0||selected.getDay()===6));render();send('select:'+key(selected))}}
function toggleRewards(){{const list=document.getElementById('reward-list');const expanded=list.hidden;list.hidden=!expanded;document.getElementById('reward-toggle').setAttribute('aria-expanded',String(expanded))}}
function toggleAttendance(){{const content=document.getElementById('attendance-content');const expanded=content.hidden;content.hidden=!expanded;document.getElementById('attendance-toggle').setAttribute('aria-expanded',String(expanded))}}
function renderRewards(rewards){{const total=document.getElementById('reward-total');const list=document.getElementById('reward-list');list.innerHTML='';if(!Array.isArray(rewards)){{total.textContent='Not available';list.textContent='Rewards unavailable';return}}total.textContent=rewards.length+' '+(rewards.length===1?'point':'points');if(!rewards.length){{list.textContent='No rewards recorded';return}}for(const reward of rewards){{const item=document.createElement('div');item.className='menu-reward';const top=document.createElement('div');top.className='menu-reward-top';const reason=document.createElement('span');reason.textContent=reward.reason||'House point';const points=document.createElement('span');points.className='menu-reward-points';points.textContent='+1 pt';top.append(reason,points);item.append(top);if(reward.notes){{const note=document.createElement('div');note.className='menu-reward-note';note.textContent=reward.notes;item.append(note)}}const date=reward.date?new Date(reward.date):null;const dateText=date&&!Number.isNaN(date.getTime())?fmt(date,{{day:'numeric',month:'short',year:'numeric'}}):'';const meta=[dateText,reward.teacher,reward.subject].filter(Boolean).join(' · ');if(meta){{const details=document.createElement('div');details.className='menu-reward-meta';details.textContent=meta;item.append(details)}}list.append(item)}}}}
function renderAttendance(summary){{const chart=document.getElementById('attendance-chart');const legend=document.getElementById('attendance-legend');const detail=document.getElementById('attendance-detail');const summaryLabel=document.getElementById('attendance-summary');if(!summary||!Number.isFinite(summary.total_marks)||summary.total_marks<0){{chart.hidden=true;legend.hidden=true;summaryLabel.textContent='Not available';detail.textContent='Attendance unavailable';return}}const total=summary.total_marks;const absent=Math.max(0,Math.min(total,summary.absent_marks||0));if(!total){{chart.hidden=true;legend.hidden=true;summaryLabel.textContent='No marks';detail.textContent='No attendance marks';return}}const present=total-absent;const percentage=Math.round(present*100/total);chart.hidden=false;legend.hidden=false;chart.style.setProperty('--present',percentage+'%');chart.setAttribute('aria-label',percentage+'% present');document.getElementById('present-percent').textContent=percentage+'%';summaryLabel.textContent=percentage+'% present';detail.textContent=total+' attendance marks · '+absent+' absent'}}
function updateStudent(value){{student=value;const name=document.getElementById('student-name'),image=document.getElementById('portrait'),fallback=document.getElementById('avatar-fallback');if(!value){{name.textContent='Not signed in';image.removeAttribute('src');image.style.display='none';fallback.style.display='block';renderRewards(null);renderAttendance(null);render();return}}name.textContent=value.name;if(value.portrait){{image.src=value.portrait;image.style.display='block';fallback.style.display='none'}}renderRewards(value.rewards);renderAttendance(value.attendance);render()}}
function setPrefs(value){{const hadWeekends=!!prefs.show_weekends;Object.assign(prefs,value);if(hadWeekends&&!prefs.show_weekends&&(selected.getDay()===0||selected.getDay()===6)){{selected.setDate(selected.getDate()-(selected.getDay()===6?1:2));send('select:'+key(selected))}}render()}}function updateData(value){{timetable=value;document.getElementById('sync-status').textContent='Updated just now';render()}}function setStatus(value){{document.getElementById('sync-status').textContent=value}}
function render(){{document.getElementById('calendar-section').hidden=!prefs.show_calendar;const dayKey=key(selected);const lessons=timetable.lessons.filter(lesson=>lesson.date===dayKey).sort((a,b)=>a.start.localeCompare(b.start));const clubs=prefs.show_clubs?timetable.clubs.filter(club=>club.date===dayKey):[];const entries=[...lessons.map(item=>({{...item,kind:'lesson'}})),...clubs.map(item=>({{...item,kind:'club'}}))].sort((a,b)=>a.start.localeCompare(b.start));document.getElementById('day-title').textContent=fmt(selected,{{weekday:'long',day:'numeric',month:'long'}});const countParts=[];if(lessons.length)countParts.push(lessons.length+' '+(lessons.length===1?'lesson':'lessons'));if(clubs.length)countParts.push(clubs.length+' '+(clubs.length===1?'club':'clubs'));document.getElementById('lesson-count').textContent=countParts.join(' · ');const schedule=document.getElementById('schedule');schedule.innerHTML='';if(!student){{const empty=document.createElement('div');empty.className='empty';empty.innerHTML='<div><strong>Not signed in</strong><span>Open Settings to enter your portal URL and credentials.</span></div>';schedule.append(empty);return}}if(!entries.length){{const empty=document.createElement('div');empty.className='empty';empty.innerHTML='<div><strong>No lessons or clubs scheduled</strong><span>Choose another day to view your timetable.</span></div>';schedule.append(empty)}}else{{for(const entry of entries){{const isClub=entry.kind==='club';const card=document.createElement('article');card.className='lesson'+(isClub?' club':'');const start=new Date(entry.start),end=new Date(entry.end);const time=document.createElement('div');time.className='time';const formatter=prefs.use_24_hour_time?{{hour:'2-digit',minute:'2-digit',hourCycle:'h23'}}:{{hour:'numeric',minute:'2-digit',hour12:true}};time.textContent=fmt(start,formatter)+'\n'+fmt(end,formatter);const body=document.createElement('div');const title=document.createElement('div');title.className='lesson-title';title.textContent=entry.subject;const detail=document.createElement('div');detail.className='detail';for(const value of [isClub?'Club':'',entry.period,prefs.show_room?entry.room:'',prefs.show_teacher?entry.teacher:''])if(value){{const text=document.createElement('span');text.className=isClub&&value==='Club'?'club-label':'';text.textContent=value;detail.append(text)}}body.append(title,detail);card.append(time,body);schedule.append(card)}}}}}}
if(student)updateStudent(student);render();
</script></body></html>"#)
        .replace("%PREFS%", &settings_json)
        .replace("%STUDENT%", &student_json)
        .replace("%STATUS%", &status_json)
}

#[derive(Debug)]
enum UserEvent {
    SignIn(i64, String),
    LoginFinished(i64, String, Result<PortalData, String>),
    Menu(MenuEvent),
    Tray(TrayIconEvent),
    HidePopover(u64),
    Ui(String),
}

fn make_webview(
    window: &Window,
    html: String,
    proxy: tao::event_loop::EventLoopProxy<UserEvent>,
    transparent: bool,
) -> WebView {
    WebViewBuilder::new()
        .with_html(html)
        .with_transparent(transparent)
        .with_ipc_handler(move |request| {
            let _ = proxy.send_event(UserEvent::Ui(request.body().to_string()));
        })
        .build(window)
        .expect("Could not create Schoolview webview")
}

fn selected_week(selected: NaiveDate) -> i64 {
    (selected - Local::now().date_naive())
        .num_days()
        .div_euclid(7)
}

fn lesson_payload(data: &PortalData) -> Value {
    let serialize = |items: &[Lesson]| {
        items
            .iter()
            .map(|lesson| {
                json!({
                    "date": lesson.date.format("%Y-%m-%d").to_string(),
                    "start": lesson.start.to_rfc3339(),
                    "end": lesson.end.to_rfc3339(),
                    "subject": lesson.subject,
                    "period": lesson.period,
                    "room": lesson.room,
                    "teacher": lesson.teacher
                })
            })
            .collect::<Vec<_>>()
    };
    json!({
        "lessons": serialize(&data.lessons),
        "clubs": serialize(&data.clubs)
    })
}

fn graduationcap_icon() -> Icon {
    let pixels = include_bytes!("../assets/graduationcap.rgba").to_vec();
    Icon::from_rgba(pixels, 44, 44).expect("Could not create graduation-cap menu-bar icon")
}

fn place_calendar_popover(
    window: &Window,
    cursor: PhysicalPosition<f64>,
    tray_rect: tray_icon::Rect,
) {
    let scale = window.scale_factor();
    let width = 360.0 * scale;
    let screen_width = window
        .current_monitor()
        .map(|monitor| f64::from(monitor.size().width))
        .unwrap_or(width);
    let x = (cursor.x - width / 2.0).clamp(0.0, (screen_width - width).max(0.0));
    let y = tray_rect.position.y + f64::from(tray_rect.size.height);
    window.set_outer_position(PhysicalPosition::new(x, y));
}

fn main() {
    #[cfg(not(target_os = "macos"))]
    {
        eprintln!("Schoolview currently targets macOS only.");
        return;
    }
    #[cfg(target_os = "macos")]
    run_macos();
}

#[cfg(target_os = "macos")]
fn run_macos() {
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let mut settings = load_settings();
    let updates_configured = unsafe { schoolview_sparkle_start() != 0 };
    let selected_day = Local::now().date_naive();
    let settings_item = MenuItem::with_id(
        "menu-settings",
        if settings.onboarding_complete {
            "Settings…"
        } else {
            "Continue Setup…"
        },
        true,
        None,
    );
    let updates_item = MenuItem::with_id("menu-updates", "Check for Updates…", true, None);
    let legal_item = MenuItem::with_id("menu-legal", "Privacy & Legal", true, None);
    let separator = PredefinedMenuItem::separator();
    let quit_item = MenuItem::with_id("menu-quit", "Quit Schoolview", true, None);
    let tray_menu = Submenu::with_items(
        "Schoolview",
        true,
        &[
            &settings_item,
            &updates_item,
            &legal_item,
            &separator,
            &quit_item,
        ],
    )
    .expect("Could not create Schoolview menu");
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(tray_menu))
        .with_icon(graduationcap_icon())
        .with_icon_as_template(true)
        .with_tooltip("Schoolview")
        .with_menu_on_left_click(false)
        .build()
        .expect("Could not create Schoolview menu-bar icon");

    let calendar_window = WindowBuilder::new()
        .with_title("Schoolview Calendar")
        .with_inner_size(LogicalSize::new(360.0, 610.0))
        .with_position(PhysicalPosition::new(0.0, 24.0))
        .with_resizable(false)
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top(true)
        .with_visible(false)
        .build(&event_loop)
        .expect("Could not create calendar popover");
    let settings_window = WindowBuilder::new()
        .with_title("Schoolview Settings")
        .with_inner_size(LogicalSize::new(570.0, 690.0))
        .with_min_inner_size(LogicalSize::new(500.0, 600.0))
        .with_resizable(true)
        .with_visible(false)
        .build(&event_loop)
        .expect("Could not create settings window");
    let onboarding_window = WindowBuilder::new()
        .with_title("Welcome to Schoolview")
        .with_fullscreen(Some(Fullscreen::Borderless(None)))
        .with_resizable(false)
        .with_visible(false)
        .build(&event_loop)
        .expect("Could not create onboarding window");
    let calendar_webview = make_webview(
        &calendar_window,
        calendar_popover_html(&settings, None),
        proxy.clone(),
        true,
    );
    let settings_webview = make_webview(
        &settings_window,
        unified_settings_html(&settings, None),
        proxy.clone(),
        false,
    );
    let onboarding_webview = make_webview(
        &onboarding_window,
        onboarding_html(&settings),
        proxy.clone(),
        false,
    );
    let mut pending_email = None;
    let mut latest_data: Option<PortalData> = None;
    let mut selected_day = selected_day;
    let mut loaded_weeks = HashSet::new();
    let mut loading_weeks = HashSet::new();
    let mut popover_open = false;
    let mut popover_generation = 0_u64;

    let tray_proxy = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        let _ = tray_proxy.send_event(UserEvent::Tray(event));
    }));
    let menu_proxy = proxy.clone();
    MenuEvent::set_event_handler(Some(move |event| {
        let _ = menu_proxy.send_event(UserEvent::Menu(event));
    }));

    if !settings.onboarding_complete {
        onboarding_window.set_visible(true);
        onboarding_window.set_focus();
    } else if settings.portal_url.is_empty() {
        let _ = calendar_webview
            .evaluate_script("setStatus('Portal URL needed — open Settings to get started.')");
    } else if read_secret("username").is_ok() && read_secret("password").is_ok() {
        loading_weeks.insert(0);
        let _ = proxy.send_event(UserEvent::SignIn(0, settings.portal_url.clone()));
    } else {
        let _ = calendar_webview
            .evaluate_script("setStatus('Not signed in — add portal credentials in Settings.')");
    }

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(UserEvent::Menu(menu_event)) => match menu_event.id.0.as_str() {
                "menu-settings" if !settings.onboarding_complete => {
                    onboarding_window.set_visible(true);
                    onboarding_window.set_focus();
                }
                "menu-settings" => {
                    settings_window.set_visible(true);
                    settings_window.set_focus();
                }
                "menu-legal" => {
                    settings_window.set_visible(true);
                    settings_window.set_focus();
                    let _ = settings_webview.evaluate_script("openLegal()");
                }
                "menu-updates" if updates_configured => unsafe {
                    schoolview_sparkle_check_for_updates();
                },
                "menu-updates" => notify(
                    "Schoolview Beta",
                    "Sparkle updates are not configured yet. A public release repository and update key are required.",
                ),
                "menu-quit" => {
                    *control_flow = ControlFlow::Exit;
                    return;
                }
                _ => {}
            },
            Event::UserEvent(UserEvent::Tray(TrayIconEvent::Click {
                id,
                position,
                rect,
                button: MouseButton::Left,
                button_state: MouseButtonState::Down,
            })) if id == *tray.id() => {
                popover_generation = popover_generation.wrapping_add(1);
                if popover_open {
                    popover_open = false;
                    calendar_window.set_visible(false);
                } else {
                    popover_open = true;
                    place_calendar_popover(&calendar_window, position, rect);
                    calendar_window.set_visible(true);
                    calendar_window.set_focus();
                }
            }
            Event::UserEvent(UserEvent::HidePopover(generation))
                if generation == popover_generation && popover_open =>
            {
                popover_open = false;
                calendar_window.set_visible(false);
            }
            Event::UserEvent(UserEvent::Ui(command)) => {
                if command == "quit" || command == "menu-quit" {
                    *control_flow = ControlFlow::Exit;
                    return;
                } else if command == "onboarding:portal" {
                    if let Some(portal_url) = prompt_portal_url(&settings.portal_url) {
                        settings.portal_url = portal_url.clone();
                        save_settings(&settings);
                        let encoded_url = serde_json::to_string(&portal_url)
                            .unwrap_or_else(|_| "\"\"".into());
                        let _ = onboarding_webview
                            .evaluate_script(&format!("onboardingSetPortal({encoded_url})"));
                        let _ = settings_webview
                            .evaluate_script(&format!("updatePortalUrl({encoded_url})"));
                    }
                } else if command == "onboarding:forgot" {
                    if settings.portal_url.is_empty() {
                        notify("Schoolview", "Set your portal URL before opening its login page.");
                    } else if let Err(error) = open_portal_login(&settings.portal_url) {
                        notify("Schoolview", &error);
                    }
                } else if command == "onboarding:email" {
                    let default_email = read_secret("username").unwrap_or_default();
                    match ask_text("School email:", &default_email, false) {
                        Ok(email) if !email.trim().is_empty() => {
                            let email = email.trim().to_string();
                            pending_email = Some(email.clone());
                            let encoded_email =
                                serde_json::to_string(&email).unwrap_or_else(|_| "\"\"".into());
                            let _ = onboarding_webview.evaluate_script(&format!(
                                "onboardingSetEmail({encoded_email})"
                            ));
                        }
                        Ok(_) => notify("Schoolview", "Email cannot be empty."),
                        Err(error) if error != "Cancelled" => notify("Schoolview", &error),
                        Err(_) => {}
                    }
                } else if command == "onboarding:password" {
                    let Some(email) = pending_email.as_deref() else {
                        notify("Schoolview", "Enter your school email before your password.");
                        return;
                    };
                    match ask_text("Password you created on the portal:", "", true) {
                        Ok(password) if !password.is_empty() => {
                            if let Err(error) = save_secret("username", email)
                                .and_then(|_| save_secret("password", &password))
                            {
                                notify(
                                    "Schoolview",
                                    &format!("Could not save credentials: {error}"),
                                );
                            } else if settings.portal_url.is_empty() {
                                notify(
                                    "Schoolview",
                                    "Set your portal URL before signing in.",
                                );
                            } else {
                                settings.credentials_working = false;
                                save_settings(&settings);
                                let _ = onboarding_webview.evaluate_script("showPage(5)");
                                let week = selected_week(selected_day);
                                if loading_weeks.insert(week) {
                                    let _ = calendar_webview
                                        .evaluate_script("setStatus('Checking credentials…')");
                                    let _ = proxy.send_event(UserEvent::SignIn(
                                        week,
                                        settings.portal_url.clone(),
                                    ));
                                }
                            }
                        }
                        Ok(_) => notify("Schoolview", "Password cannot be empty."),
                        Err(error) if error != "Cancelled" => notify("Schoolview", &error),
                        Err(_) => {}
                    }
                } else if command == "onboarding:finish" {
                    if pending_email.is_none()
                        || settings.portal_url.is_empty()
                        || read_secret("password").is_err()
                    {
                        notify(
                            "Schoolview",
                            "Finish the portal and account steps before completing setup.",
                        );
                    } else {
                        settings.onboarding_complete = true;
                        save_settings(&settings);
                        settings_item.set_text("Settings…");
                        onboarding_window.set_visible(false);
                        settings_window.set_visible(true);
                        settings_window.set_focus();
                    }
                } else if command == "open-settings" {
                    popover_generation = popover_generation.wrapping_add(1);
                    popover_open = false;
                    calendar_window.set_visible(false);
                    settings_window.set_visible(true);
                    settings_window.set_focus();
                } else if command == "quit" {
                    *control_flow = ControlFlow::Exit;
                    return;
                } else if command == "refresh" {
                    if settings.portal_url.is_empty() {
                        let _ = calendar_webview.evaluate_script(
                            "setStatus('Portal URL needed — open Settings to get started.')",
                        );
                    } else {
                        let week = selected_week(selected_day);
                        if loading_weeks.insert(week) {
                            let _ = calendar_webview.evaluate_script("setStatus('Refreshing timetable…')");
                            let _ = proxy.send_event(UserEvent::SignIn(week, settings.portal_url.clone()));
                        }
                    }
                } else if let Some(value) = command.strip_prefix("select:") {
                    if let Ok(date) = NaiveDate::parse_from_str(value, "%Y-%m-%d") {
                        selected_day = date;
                        let week = selected_week(selected_day);
                        if !settings.portal_url.is_empty()
                            && !loaded_weeks.contains(&week)
                            && loading_weeks.insert(week)
                        {
                            let _ = calendar_webview.evaluate_script("setStatus('Loading timetable…')");
                            let _ = proxy.send_event(UserEvent::SignIn(week, settings.portal_url.clone()));
                        }
                    }
                } else if command == "edit-portal-url" {
                    if let Some(portal_url) = prompt_portal_url(&settings.portal_url) {
                        if portal_url != settings.portal_url {
                            settings.portal_url = portal_url.clone();
                            settings.credentials_working = false;
                            loaded_weeks.clear();
                            loading_weeks.clear();
                            latest_data = None;
                            save_settings(&settings);
                            let _ = calendar_webview.evaluate_script(
                                "updateData({lessons:[],clubs:[]});updateStudent(null)",
                            );
                            let _ = settings_webview.evaluate_script("updateAccount(null)");
                        }
                        let encoded_url = serde_json::to_string(&settings.portal_url)
                            .unwrap_or_else(|_| "\"\"".into());
                        let _ = settings_webview
                            .evaluate_script(&format!("updatePortalUrl({encoded_url})"));
                        if settings.portal_url.is_empty() {
                            let _ = calendar_webview.evaluate_script(
                                "setStatus('Portal URL needed — open Settings to get started.')",
                            );
                        } else if read_secret("username").is_ok() && read_secret("password").is_ok() {
                            let week = selected_week(selected_day);
                            if loading_weeks.insert(week) {
                                let _ = calendar_webview.evaluate_script("setStatus('Signing in…')");
                                let _ = settings_webview.evaluate_script(
                                    "setConnectionStatus('Signing in…')",
                                );
                                let _ = proxy.send_event(UserEvent::SignIn(
                                    week,
                                    settings.portal_url.clone(),
                                ));
                            }
                        } else {
                            let _ = calendar_webview.evaluate_script(
                                "setStatus('Not signed in — add portal credentials in Settings.')",
                            );
                        }
                    }
                } else if command == "edit-credentials" {
                    if set_credentials() {
                        settings.credentials_working = false;
                        save_settings(&settings);
                        let week = selected_week(selected_day);
                        if settings.portal_url.is_empty() {
                            let _ = calendar_webview.evaluate_script(
                                "setStatus('Portal URL needed — set it in Settings before signing in.')",
                            );
                        } else if loading_weeks.insert(week) {
                            let _ = calendar_webview.evaluate_script("setStatus('Checking credentials…')");
                            let _ = settings_webview.evaluate_script(
                                "setConnectionStatus('Signing in…')",
                            );
                            let _ = proxy.send_event(UserEvent::SignIn(
                                week,
                                settings.portal_url.clone(),
                            ));
                        }
                    }
                } else if let Some(rest) = command.strip_prefix("setting:") {
                    let parts: Vec<&str> = rest.split(':').collect();
                    if parts.len() == 2 {
                        let value = parts[1] == "true";
                        match parts[0] {
                            "show_teacher" => settings.show_teacher = value,
                            "show_room" => settings.show_room = value,
                            "use_24_hour_time" => settings.use_24_hour_time = value,
                            "show_weekends" => settings.show_weekends = value,
                            "show_calendar" => settings.show_calendar = value,
                            "show_clubs" => settings.show_clubs = value,
                            _ => {}
                        }
                        save_settings(&settings);
                        let encoded = serde_json::to_string(&settings).unwrap_or_else(|_| "{}".into());
                        let _ = calendar_webview.evaluate_script(&format!("setPrefs({encoded})"));
                    }
                }
            }
            Event::UserEvent(UserEvent::SignIn(week, portal_url)) => {
                let p = proxy.clone();
                std::thread::spawn(move || {
                    let result = sign_in(week, portal_url.clone());
                    let _ = p.send_event(UserEvent::LoginFinished(week, portal_url, result));
                });
            }
            Event::UserEvent(UserEvent::LoginFinished(week, portal_url, result)) => {
                if portal_url != settings.portal_url {
                    return;
                }
                match result {
                Ok(data) => {
                    loading_weeks.remove(&week);
                    loaded_weeks.insert(week);
                    settings.credentials_working = true;
                    save_settings(&settings);
                    let week_start = Local::now().date_naive() + chrono::Duration::days(week * 7);
                    let week_end = week_start + chrono::Duration::days(7);
                    if let Some(old) = latest_data.as_mut() {
                        old.lessons.retain(|lesson| lesson.date < week_start || lesson.date >= week_end);
                        old.lessons.extend(data.lessons);
                        old.lessons.sort_by(|a, b| a.start.cmp(&b.start));
                        old.clubs.retain(|club| club.date < week_start || club.date >= week_end);
                        old.clubs.extend(data.clubs);
                        old.clubs.sort_by(|a, b| a.start.cmp(&b.start));
                        old.student = data.student;
                    } else {
                        latest_data = Some(data);
                    }
                    if let Some(data) = latest_data.as_ref() {
                        let payload = serde_json::to_string(&lesson_payload(data))
                            .unwrap_or_else(|_| r#"{"lessons":[]}"#.into());
                        let _ = calendar_webview.evaluate_script(&format!("updateData({payload})"));
                    }
                    if let Some(student) = latest_data.as_ref().map(|d| &d.student) {
                        let calendar_student = serde_json::to_string(&student_menu_payload(student))
                            .unwrap_or_else(|_| "null".into());
                        let settings_student = serde_json::to_string(&student_payload(student))
                            .unwrap_or_else(|_| "null".into());
                        let _ = calendar_webview
                            .evaluate_script(&format!("updateStudent({calendar_student})"));
                        let _ = settings_webview
                            .evaluate_script(&format!("updateAccount({settings_student})"));
                        let _ = settings_webview
                            .evaluate_script("setConnectionStatus('Connected')");
                    }
                }
                Err(error) => {
                    loading_weeks.remove(&week);
                    settings.credentials_working = false;
                    save_settings(&settings);
                    let message = serde_json::to_string(&error)
                        .unwrap_or_else(|_| "\"Sign-in failed\"".into());
                    let _ = calendar_webview.evaluate_script(&format!("setStatus({message})"));
                    let _ = settings_webview
                        .evaluate_script(&format!("setConnectionStatus({message})"));
                }
                }
            }
            Event::WindowEvent { window_id, event: WindowEvent::CloseRequested, .. } => {
                if window_id == settings_window.id() { settings_window.set_visible(false); }
                else if window_id == onboarding_window.id() { onboarding_window.set_visible(false); }
            }
            Event::WindowEvent { window_id, event: WindowEvent::Focused(false), .. }
                if window_id == calendar_window.id() =>
            {
                let generation = popover_generation;
                let dismiss_proxy = proxy.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(120));
                    let _ = dismiss_proxy.send_event(UserEvent::HidePopover(generation));
                });
            }
            Event::WindowEvent { window_id, event: WindowEvent::Focused(true), .. }
                if window_id == calendar_window.id() =>
            {
                popover_generation = popover_generation.wrapping_add(1);
                popover_open = true;
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{
        calendar_popover_html, extract_portrait, graduationcap_icon, normalize_portal_url,
        parse_attendance_summary, parse_lessons, parse_pupil_rewards, parse_student_profile,
        rewards_widget_id, unified_settings_html, Settings,
    };
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use serde_json::json;

    fn png_header(width: u32, height: u32) -> String {
        let mut bytes = vec![0; 24];
        bytes[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        bytes[16..20].copy_from_slice(&width.to_be_bytes());
        bytes[20..24].copy_from_slice(&height.to_be_bytes());
        STANDARD.encode(bytes)
    }

    #[test]
    fn weekends_are_off_by_default() {
        assert!(!Settings::default().show_weekends);
    }

    #[test]
    fn portal_login_url_is_normalized_to_its_origin() {
        assert_eq!(
            normalize_portal_url("https://portal.example.edu/login").unwrap(),
            "https://portal.example.edu"
        );
    }

    #[test]
    fn portal_urls_must_use_https() {
        assert!(normalize_portal_url("http://portal.example.edu/login").is_err());
    }

    #[test]
    fn unconfigured_views_explain_how_to_sign_in() {
        let settings = Settings::default();
        let popover = calendar_popover_html(&settings, None);
        let settings_page = unified_settings_html(&settings, None);

        assert!(popover.contains("Portal URL needed"));
        assert!(popover.contains("Not signed in"));
        assert!(settings_page.contains("Portal URL"));
        assert!(settings_page.contains("Not signed in"));
    }

    #[test]
    fn new_display_settings_default_on_and_old_settings_keep_defaults() {
        let defaults = Settings::default();
        assert!(defaults.show_calendar);
        assert!(defaults.show_clubs);
        let old_settings = serde_json::from_value::<Settings>(json!({
            "show_teacher": false,
            "show_room": true,
            "use_24_hour_time": true,
            "show_weekends": false,
            "show_account_in_menu": true,
            "show_today_in_menu": true,
            "credentials_working": false
        }))
        .unwrap();
        assert!(old_settings.show_calendar);
        assert!(old_settings.show_clubs);
        assert!(!old_settings.show_teacher);
        assert!(old_settings.portal_url.is_empty());
    }

    #[test]
    fn reads_the_pupil_id_from_the_student_profile() {
        let profile = json!({
            "data": [{
                "id": 123456,
                "attributes": {"first_name": "Sample", "last_name": "Student"}
            }]
        });

        assert_eq!(
            parse_student_profile(&profile).unwrap().pupil_id.as_deref(),
            Some("123456")
        );
    }

    #[test]
    fn parses_pupil_reward_entries() {
        let response = json!({
            "pupilRewards": [{
                "date": "2026-12-02T23:00:00Z",
                "teacher": "Sample Teacher",
                "points": 0,
                "notes": "Great work",
                "reason": "Curiosity",
                "subject": ""
            }]
        });
        let rewards = parse_pupil_rewards(&response).unwrap();
        assert_eq!(rewards.len(), 1);
        assert_eq!(rewards[0].reason, "Curiosity");
        assert_eq!(rewards[0].notes, "Great work");
    }

    #[test]
    fn counts_absence_records_across_am_and_pm_marks() {
        let response = json!({
            "attendances": [
                {"attendanceType": "present", "name": "Present", "period": "am"},
                {"attendanceType": "absent", "name": "Authorised Absence", "period": "pm"},
                {"attendanceType": "present", "name": "Authorised Absence", "period": "am"},
                {"attendanceType": "authorised", "name": "Illness", "notes": "Illness", "period": "am"},
                {"attendanceType": "present", "name": "Present", "period": "am"}
            ]
        });
        let summary = parse_attendance_summary(&response).unwrap();
        assert_eq!(summary.total_marks, 5);
        assert_eq!(summary.absent_marks, 3);
    }

    #[test]
    fn parses_cocurricular_events_like_timetable_entries() {
        let events = json!({
            "data": [{
                "attributes": {
                    "start": "2026-12-08T15:00:00+01:00",
                    "end": "2026-12-08T16:00:00+01:00",
                    "name": "Chess Club",
                    "period_name": "After school",
                    "location": "Room 12"
                }
            }]
        });
        let clubs = parse_lessons(&events);
        assert_eq!(clubs.len(), 1);
        assert_eq!(clubs[0].subject, "Chess Club");
        assert_eq!(clubs[0].room, "Room 12");
    }

    #[test]
    fn finds_rewards_widget_for_portrait_page() {
        let dashboard = json!({
            "data": [{
                "relationships": {
                    "widgets": {
                        "data": [
                            {
                                "id": 88,
                                "attributes": {"title": "Rewards"}
                            },
                            {
                                "id": 89,
                                "attributes": {"title": "Attendance"}
                            }
                        ]
                    }
                }
            }]
        });

        assert_eq!(rewards_widget_id(&dashboard).as_deref(), Some("88"));
    }

    #[test]
    fn extracts_only_portrait_shaped_inline_pngs() {
        let portrait = png_header(150, 200);
        let html = format!(r#"<img src="data:image/png;base64,{portrait}">"#);
        assert_eq!(
            extract_portrait(&html),
            Some(format!("data:image/png;base64,{portrait}"))
        );

        let square = png_header(150, 150);
        assert_eq!(
            extract_portrait(&format!(r#"<img src="data:image/png;base64,{square}">"#)),
            None
        );
    }

    #[test]
    fn builds_a_graduationcap_menubar_icon() {
        let _ = graduationcap_icon();
    }
}
