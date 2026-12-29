//! Shows "Playing AG's Launcher" on Discord while the launcher is open,
//! with the version and instance while Minecraft is running.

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

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Talks to Discord on its own thread so the launcher never waits for it.
pub fn start(mut enabled: bool) -> Sender<Msg> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let opened = now_ms();
        let mut sessions: Vec<Session> = Vec::new();
        let mut client = None;
        loop {
            if enabled {
                if client.is_none() {
                    let mut new = DiscordIpcClient::new(APP_ID);
                    client = new.connect().ok().map(|_| new);
                }
                if let Some(c) = client.as_mut() {
                    if show(c, sessions.last(), opened).is_none() {
                        client = None;
                    }
                }
            } else if let Some(mut c) = client.take() {
                let _ = c.clear_activity();
                let _ = c.recv();
                let _ = c.close();
            }

            // The timeout retries if Discord is opened or restarted later.
            match rx.recv_timeout(Duration::from_secs(15)) {
                Ok(Msg::Start { id, name, version }) => {
                    let since = now_ms();
                    sessions.push(Session { id, name, version, since });
                }
                Ok(Msg::Stop(id)) => sessions.retain(|s| s.id != id),
                Ok(Msg::Enabled(on)) => enabled = on,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    tx
}

fn show(client: &mut DiscordIpcClient, game: Option<&Session>, opened: i64) -> Option<()> {
    let (details, state, since) = match game {
        Some(s) => (
            format!("Playing Minecraft {}", s.version),
            format!("Instance: {}", s.name),
            s.since,
        ),
        None => ("In the launcher".to_string(), "Getting ready to play".to_string(), opened),
    };
    // Discord rejects text over 128 characters.
    let state: String = state.chars().take(128).collect();
    let activity = Activity::new()
        .details(details)
        .state(state)
        .timestamps(Timestamps::new().start(since))
        .assets(Assets::new().large_image("logo").large_text("AG's Launcher"));
    client.set_activity(activity).ok()?;
    client.recv().ok()?; // read the reply so the pipe does not fill up
    Some(())
}
