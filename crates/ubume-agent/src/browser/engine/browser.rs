//! One Chromium process and its contexts.

use std::collections::VecDeque;
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ubume_core::Platform;
use ubume_json::json;

use super::connection::{Connection, join_within};
use super::frames::ContextState;
use super::sys::{self, Process, Spawn, Spawned};
use super::{ContextOptions, Failure, FailureKind, Launch, Limit, Page, args};

/// How long Chromium has to end once asked.
const CLOSE_GRACE: Duration = Duration::from_millis(800);

/// How long the threads have to end after the browser's group was killed, and how long the
/// removal of the profile is tried. Ubume kills its worker two seconds after it asked it to
/// end, so all the waits of a close together stay under that.
const JOIN_GRACE: Duration = Duration::from_millis(200);
const REMOVAL_GRACE: Duration = Duration::from_millis(500);

/// How much of Chromium's standard error is kept to explain a failed start.
const ERRORS_KEPT: usize = 4096;

struct Running {
    process: Process,
    errors: JoinHandle<()>,
}

/// One browser process. Dropping it kills it.
pub struct Browser {
    connection: Arc<Connection>,
    pid: u32,
    running: Mutex<Option<Running>>,
    profile: PathBuf,
    errors: Arc<Mutex<VecDeque<u8>>>,
}

impl Browser {
    pub fn launch(launch: &Launch<'_>, limit: Limit<'_>) -> Result<Browser, Failure> {
        let env = &launch.host.env;
        let temporary = if launch.host.platform == Platform::Win32 {
            env.get("TEMP").or_else(|| env.get("TMP"))
        } else {
            env.get("TMPDIR")
        };
        let temporary = temporary
            .filter(|folder| !folder.is_empty())
            .map_or_else(std::env::temp_dir, PathBuf::from);
        let profile = temporary.join(format!(
            "ubume-browser-profile-{}",
            uuid::Uuid::new_v4().simple()
        ));
        sys::create_private_dir(&profile).map_err(|error| {
            Failure::failed(format!(
                "The browser's profile folder was not made: {error}"
            ))
        })?;
        let arguments = args::launch_args(launch.headless, launch.args, &profile.to_string_lossy());
        let variables: Vec<(String, String)> = env
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        let started = sys::spawn(&Spawn {
            program: launch.executable,
            args: &arguments,
            env: &variables,
        });
        let Spawned {
            process,
            to_child,
            from_child,
            errors: mut from_errors,
        } = match started {
            Ok(started) => started,
            Err(error) => {
                remove_profile(&profile);
                return Err(Failure::failed(format!("Chromium did not start: {error}")));
            }
        };
        let errors = Arc::new(Mutex::new(VecDeque::new()));
        let kept = errors.clone();
        let reading = thread::spawn(move || {
            let mut buffer = [0u8; 4096];
            while let Ok(count @ 1..) = from_errors.read(&mut buffer) {
                let mut kept = lock(&kept);
                kept.extend(&buffer[..count]);
                let over = kept.len().saturating_sub(ERRORS_KEPT);
                kept.drain(..over);
            }
        });
        let browser = Browser {
            connection: Connection::start(
                from_child,
                to_child,
                launch.headless,
                launch.host.platform,
            ),
            pid: process.id(),
            running: Mutex::new(Some(Running {
                process,
                errors: reading,
            })),
            profile,
            errors,
        };
        match browser.greet(limit) {
            Ok(()) => Ok(browser),
            Err(mut failure) => {
                browser.end();
                let errors: Vec<u8> = lock(&browser.errors).iter().copied().collect();
                let errors = String::from_utf8_lossy(&errors);
                if !errors.trim().is_empty() {
                    failure.message = format!("{}\n{}", failure.message, errors.trim());
                }
                Err(failure)
            }
        }
    }

    fn greet(&self, limit: Limit<'_>) -> Result<(), Failure> {
        let version = self
            .connection
            .call("", "Browser.getVersion", json!({}), limit)?;
        self.connection.lock().user_agent = version["userAgent"].as_str().unwrap_or("").to_string();
        self.connection.call(
            "",
            "Target.setAutoAttach",
            json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true }),
            limit,
        )?;
        Ok(())
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn is_connected(&self) -> bool {
        self.connection.lock().closed.is_none()
    }

    /// Calls `told` once the browser is gone, from the reader thread; at once if it already is.
    pub fn on_close(&self, told: impl Fn() + Send + 'static) {
        let mut state = self.connection.lock();
        if state.closed.is_none() {
            state.close_callbacks.push(Box::new(told));
            return;
        }
        drop(state);
        told();
    }

    /// Disposes of the contexts, asks Chromium to close, and ends it if it has not within a
    /// short while.
    pub fn close(&self) {
        let mut running = lock(&self.running);
        if let Some(running) = running.as_mut() {
            {
                let mut state = self.connection.lock();
                let contexts: Vec<String> = state.contexts.keys().cloned().collect();
                for context in contexts {
                    state.tell(
                        "",
                        "Target.disposeBrowserContext",
                        json!({ "browserContextId": context }),
                    );
                }
                state.tell("", "Browser.close", json!({}));
            }
            running.process.wait(CLOSE_GRACE);
        }
        drop(running);
        self.end();
    }

    /// Ends the process and everything it started, and removes its profile.
    fn end(&self) {
        let Some(mut running) = lock(&self.running).take() else {
            return;
        };
        running.process.end();
        self.connection.join(JOIN_GRACE);
        join_within(vec![running.errors], JOIN_GRACE);
        remove_profile(&self.profile);
    }

    pub fn new_context(
        &self,
        options: ContextOptions,
        limit: Limit<'_>,
    ) -> Result<Context, Failure> {
        let server = options.proxy.url.trim_end_matches('/').to_string();
        let answer = self.connection.call(
            "",
            "Target.createBrowserContext",
            json!({
                "disposeOnDetach": true,
                "proxyServer": server,
                "proxyBypassList": "<-loopback>"
            }),
            limit,
        )?;
        let id = answer["browserContextId"]
            .as_str()
            .unwrap_or("")
            .to_string();
        self.connection.lock().contexts.insert(
            id.clone(),
            ContextState {
                options: Arc::new(options),
            },
        );
        self.connection.call(
            "",
            "Browser.setDownloadBehavior",
            json!({ "behavior": "deny", "browserContextId": id, "eventsEnabled": true }),
            limit,
        )?;
        Ok(Context {
            connection: self.connection.clone(),
            id,
        })
    }

    /// The folder Chromium keeps its profile in while it runs.
    pub fn profile(&self) -> &std::path::Path {
        &self.profile
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.end();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Removes the profile, trying for a while: a file may still be in use for a moment.
fn remove_profile(profile: &std::path::Path) {
    let until = Instant::now() + REMOVAL_GRACE;
    while let Err(error) = std::fs::remove_dir_all(profile) {
        if error.kind() == std::io::ErrorKind::NotFound || Instant::now() >= until {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// A browser context: its own cookies and storage, its own proxy, gone with the browser.
pub struct Context {
    connection: Arc<Connection>,
    id: String,
}

impl Context {
    pub fn new_page(&self, limit: Limit<'_>) -> Result<Page, Failure> {
        let answer = self.connection.call(
            "",
            "Target.createTarget",
            json!({ "url": "about:blank", "browserContextId": self.id }),
            limit,
        )?;
        let target = answer["targetId"].as_str().unwrap_or("").to_string();
        self.connection.wait(limit, |state| {
            let page = state.pages.get(&target)?;
            if let Some(why) = &page.failed {
                return Some(Err(Failure::failed(why.clone())));
            }
            if page.closed {
                return Some(Err(Failure::new(
                    FailureKind::Closed,
                    "Target page has been closed",
                )));
            }
            page.ready.then_some(Ok(()))
        })?;
        Ok(Page::new(self.connection.clone(), &target))
    }

    /// The open pages, oldest first.
    pub fn pages(&self) -> Vec<Page> {
        let state = self.connection.lock();
        state
            .page_order
            .iter()
            .filter(|target| {
                state
                    .pages
                    .get(*target)
                    .is_some_and(|page| page.ready && page.context == self.id)
            })
            .map(|target| Page::new(self.connection.clone(), target))
            .collect()
    }
}
