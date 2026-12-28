use serde_json::{Value, json};
use std::{ffi::c_void, io, ptr::null, sync::mpsc, thread, time::Duration};
use windows_sys::Win32::Networking::WinHttp::*;

/// True only for https Discord webhook addresses
pub fn valid(url: &str) -> bool {
    split(url).is_some()
}

/// Host and path
fn split(url: &str) -> Option<(&str, &str)> {
    let rest = url.trim().strip_prefix("https://")?;
    let (host, path) = rest.split_at(rest.find('/')?);
    let known = ["discord.com", "discordapp.com", "ptb.discord.com", "canary.discord.com"].contains(&host);
    let (hook, query) = path.split_once('?').unwrap_or((path, ""));
    let (id, token) = hook.strip_prefix("/api/webhooks/")?.split_once('/')?;
    let good = known
        && !id.is_empty()
        && id.bytes().all(|b| b.is_ascii_digit())
        && !token.is_empty()
        && token.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        && query.bytes().all(|b| b.is_ascii_graphic());
    good.then_some((host, path))
}

const ICON: &[u8] = include_bytes!("../../assets/icon.png");

/// One Discord message: a card
#[derive(Default)]
pub struct Message {
    pub title: String,
    /// Below the title, empty is left out
    pub text: String,
    /// Small columns with a title and a value
    pub facts: Vec<(&'static str, String)>,
    /// Red instead of violet
    pub bad: bool,
    /// PNG
    pub picture: Option<Vec<u8>>,
}

impl Message {
    fn json(&self) -> Value {
        let fields: Vec<_> = self.facts.iter().map(|(n, v)| json!({ "name": n, "value": v, "inline": true })).collect();
        let mut card = json!({
            "author": { "name": "ReTrack Alert", "icon_url": "attachment://icon.png" },
            "title": self.title,
            "color": if self.bad { 0xf0787c } else { 0x7440e0 },
            "fields": fields,
        });
        if !self.text.is_empty() {
            card["description"] = json!(self.text);
        }
        if self.picture.is_some() {
            card["image"] = json!({ "url": "attachment://screenshot.png" });
        }
        json!({ "username": "ReTrack", "embeds": [card] })
    }
}

/// Blocks, so call it from its own thread. Gives up after a minute.
pub fn send(url: &str, message: &Message) -> io::Result<()> {
    let Some((host, path)) = split(url) else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "This is not a Discord webhook address."));
    };
    let (host, path) = (wide(host), wide(path));
    let mut files = vec![("icon.png", ICON)];
    files.extend(message.picture.as_deref().map(|png| ("screenshot.png", png)));
    let (kind, body) = form(&message.json().to_string(), &files);
    // Windows limits each part of the work, not the whole, so the total is watched here
    let (done, result) = mpsc::channel();
    thread::spawn(move || done.send(post(&host, &path, &kind, &body)));
    let status = result
        .recv_timeout(Duration::from_secs(60))
        .unwrap_or(Err(ERROR_WINHTTP_TIMEOUT))
        .map_err(|code| io::Error::other(why(code)))?;
    match status {
        200..=299 => Ok(()),
        401 | 403 | 404 => Err(io::Error::other("Discord does not know this webhook. It may have been deleted.")),
        429 => Err(io::Error::other("Discord got too many messages. Try again in a minute.")),
        500..=599 => Err(io::Error::other("Discord has a problem right now. Try again later.")),
        _ => Err(io::Error::other(format!("Discord refused the message (error {status})."))),
    }
}

/// Content type and body of a form with the message and PNG files
fn form(json: &str, files: &[(&str, &[u8])]) -> (String, Vec<u8>) {
    const EDGE: &str = "retrack-7c1f0b9e4d2a4865";
    let mut body = format!(
        "--{EDGE}\r\nContent-Disposition: form-data; name=\"payload_json\"\r\nContent-Type: application/json\r\n\r\n{json}\r\n"
    )
    .into_bytes();
    for (i, (name, png)) in files.iter().enumerate() {
        body.extend_from_slice(
            format!("--{EDGE}\r\nContent-Disposition: form-data; name=\"files[{i}]\"; filename=\"{name}\"\r\nContent-Type: image/png\r\n\r\n")
                .as_bytes(),
        );
        body.extend_from_slice(png);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{EDGE}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={EDGE}"), body)
}

fn why(code: u32) -> String {
    match code {
        ERROR_WINHTTP_TIMEOUT => "Discord did not answer in time.".into(),
        ERROR_WINHTTP_NAME_NOT_RESOLVED | ERROR_WINHTTP_CANNOT_CONNECT | ERROR_WINHTTP_CONNECTION_ERROR => {
            "Could not reach Discord. Check your internet connection.".into()
        }
        ERROR_WINHTTP_SECURE_FAILURE => "The connection to Discord is not secure, so nothing was sent.".into(),
        _ => format!("Could not send to Discord (Windows error {code})."),
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

struct Handle(*mut c_void);

impl Handle {
    fn new(h: *mut c_void) -> Result<Handle, u32> {
        if h.is_null() { Err(last_error()) } else { Ok(Handle(h)) }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn last_error() -> u32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32
}

/// Gives the HTTP status, or the Windows error
fn post(host: &[u16], path: &[u16], kind: &str, body: &[u8]) -> Result<u32, u32> {
    let ok = |result: i32| if result == 0 { Err(last_error()) } else { Ok(()) };
    let (agent, verb) = (wide("ReTrack"), wide("POST"));
    let header = wide(&format!("Content-Type: {kind}"));
    let (mut status, mut size) = (0u32, 4u32);
    unsafe {
        let session = Handle::new(WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0))?;
        ok(WinHttpSetTimeouts(session.0, 10_000, 10_000, 10_000, 10_000))?;
        let connection = Handle::new(WinHttpConnect(session.0, host.as_ptr(), 443, 0))?;
        let request = Handle::new(WinHttpOpenRequest(
            connection.0, verb.as_ptr(), path.as_ptr(), null(), null(), null(), WINHTTP_FLAG_SECURE,
        ))?;
        let never = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
        ok(WinHttpSetOption(request.0, WINHTTP_OPTION_REDIRECT_POLICY, (&raw const never).cast(), 4))?;
        let len = body.len() as u32;
        ok(WinHttpSendRequest(request.0, header.as_ptr(), u32::MAX, body.as_ptr().cast(), len, len, 0))?;
        ok(WinHttpReceiveResponse(request.0, std::ptr::null_mut()))?;
        ok(WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&raw mut status).cast(),
            &mut size,
            std::ptr::null_mut(),
        ))?;
    }
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        for host in ["discord.com", "discordapp.com", "ptb.discord.com", "canary.discord.com"] {
            assert!(valid(&format!("https://{host}/api/webhooks/123/ab-C_9")), "{host}");
        }
        assert!(valid(" https://discord.com/api/webhooks/1/a?thread_id=5\n"));
        for url in [
            "",
            "http://discord.com/api/webhooks/1/a",
            "https://discord.com",
            "https://discord.com/api/webhooks/1",
            "https://discord.com/api/webhooks/1/",
            "https://discord.com/api/webhooks//a",
            "https://discord.com/api/webhooks/x/a",
            "https://discord.com/api/webhooks/1/../../users",
            "https://discord.com/api/webhooks/1/a b",
            "https://discord.com/api/webhooks/1/a\r\nX: y",
            "https://discord.com:444/api/webhooks/1/a",
            "https://discord.com@evil.com/api/webhooks/1/a",
            "https://evil.com/https://discord.com/api/webhooks/1/a",
            "https://discord.com.evil.com/api/webhooks/1/a",
            "https://evildiscord.com/api/webhooks/1/a",
        ] {
            assert!(!valid(url), "{url}");
            assert_eq!(send(url, &Message::default()).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn form_holds_message_and_files() {
        let (kind, body) = form("{\"content\":\"hi\"}", &[("icon.png", b"\x89PNG\r\n\0"), ("b.png", b"xyz")]);
        let edge = kind.strip_prefix("multipart/form-data; boundary=").unwrap();
        let text = String::from_utf8_lossy(&body);
        let parts: Vec<_> = text.split(&format!("--{edge}")).collect();
        assert_eq!(parts.len(), 5);
        assert!(parts[1].contains("payload_json") && parts[1].ends_with("\r\n\r\n{\"content\":\"hi\"}\r\n"));
        assert!(parts[2].contains("files[0]") && parts[2].contains("icon.png") && parts[2].ends_with("PNG\r\n\0\r\n"));
        assert!(parts[3].contains("files[1]") && parts[3].ends_with("\r\n\r\nxyz\r\n"));
        assert_eq!(parts[4], "--\r\n");
    }

    #[test]
    fn card() {
        let mut m = Message { title: "Loop Finished #2".into(), facts: vec![("Runs", "2".into())], ..Default::default() };
        let j = m.json();
        let card = &j["embeds"][0];
        assert_eq!(card["title"], "Loop Finished #2");
        assert_eq!(card["fields"], json!([{ "name": "Runs", "value": "2", "inline": true }]));
        // Discord refuses empty parts, so they must be missing
        assert!(card.get("description").is_none() && card.get("image").is_none());
        (m.text, m.picture, m.bad) = ("Next".into(), Some(vec![1]), true);
        let card = &m.json()["embeds"][0];
        assert_eq!((&card["description"], &card["image"]["url"]), (&json!("Next"), &json!("attachment://screenshot.png")));
        assert_eq!(card["color"], 0xf0787c);
    }

    /// The .invalid ending never exists, so this stops before anything is sent
    #[test]
    fn no_such_host() {
        let code = post(&wide("retrack.invalid"), &wide("/"), "application/json", b"{}").unwrap_err();
        println!("error {code}: {}", why(code));
        assert!(!why(code).is_empty());
    }

    /// Talks to Discord with a webhook that does not exist, so it only runs when asked
    #[test]
    #[ignore]
    fn made_up_webhook() {
        let e = send("https://discord.com/api/webhooks/1/made-up", &Message { title: "test".into(), ..Default::default() }).unwrap_err();
        assert!(e.to_string().contains("does not know this webhook"), "{e}");
    }
}
