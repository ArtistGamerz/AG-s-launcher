//! Shows "Playing AG's Launcher" on Discord while Minecraft is running.

use discord_rich_presence::activity::{Activity, Assets, Timestamps};
use discord_rich_presence::{DiscordIpc, DiscordIpcClient};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Public ID of the AG's Launcher application (not a secret).
const APP_ID: &str = "1586811496753659916";

pub enum Msg {
    Start { id: String, name: String, version: String },
    Stop(String),
    Enabled(bool),
}

struct Session {
    id: String,
    name: String,
    version: String,
    since: i64,
}

/// Talks to Discord on its own thread so the launcher never waits for it.
pub fn start(mut enabled: bool) -> Sender<Msg> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut sessions: Vec<Session> = Vec::new();
        let mut client = None;
        loop {
            // The timeout retries if Discord is opened or restarted later.
            match rx.recv_timeout(Duration::from_secs(15)) {
                Ok(Msg::Start { id, name, version }) => {
                    let since = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0);
                    sessions.push(Session { id, name, version, since });
                }
                Ok(Msg::Stop(id)) => sessions.retain(|s| s.id != id),
                Ok(Msg::Enabled(on)) => enabled = on,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            match sessions.last().filter(|_| enabled) {
                Some(session) => {
                    if client.is_none() {
                        let mut new = DiscordIpcClient::new(APP_ID);
                        client = new.connect().ok().map(|_| new);
                    }
                    if let Some(c) = client.as_mut() {
                        if show(c, session).is_none() {
                            client = None;
                        }
                    }
                }
                None => {
                    if let Some(mut c) = client.take() {
                        let _ = c.clear_activity();
                        let _ = c.recv();
                        let _ = c.close();
                    }
                }
            }
        }
    });
    tx
}

fn show(client: &mut DiscordIpcClient, s: &Session) -> Option<()> {
    let details = format!("Minecraft {}", s.version);
    // Discord rejects text over 128 characters.
    let state: String = format!("Instance: {}", s.name).chars().take(128).collect();
    let activity = Activity::new()
        .details(details)
        .state(state)
        .timestamps(Timestamps::new().start(s.since))
        .assets(Assets::new().large_image("logo").large_text("AG's Launcher"));
    client.set_activity(activity).ok()?;
    client.recv().ok()?; // read the reply so the pipe does not fill up
    Some(())
}
