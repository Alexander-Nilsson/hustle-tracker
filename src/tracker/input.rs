//! Lock-free, ultra-low-overhead input activity & metrics monitor.
//!
//! - On Linux: uses `evdev` async `EventStream` directly on Tokio's epoll reactor
//!   (zero extra OS threads, works natively on Wayland/Hyprland AND X11, handles
//!   hot-plugged USB/Bluetooth devices, and counts keystrokes, backspaces, mouse
//!   clicks, and scroll ticks without storing any key content).
//! - On macOS/Windows: falls back to `rdev::listen` updating the same lock-free atomics.

use chrono::Utc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Snapshot of input metrics flushed into a session.
#[derive(Debug, Default, Clone, Copy)]
pub struct InputSnapshot {
    pub keystrokes: i64,
    pub backspaces: i64,
    pub mouse_clicks: i64,
    pub scroll_ticks: i64,
}

/// Shared lock-free input metrics and last-input timestamp (UTC epoch seconds).
pub struct InputMetrics {
    last_input_epoch_secs: AtomicU64,
    keystroke_count: AtomicU64,
    backspace_count: AtomicU64,
    mouse_click_count: AtomicU64,
    scroll_ticks: AtomicU64,
}

impl InputMetrics {
    pub fn new() -> Arc<Self> {
        let now = Utc::now().timestamp().max(0) as u64;
        Arc::new(Self {
            last_input_epoch_secs: AtomicU64::new(now),
            keystroke_count: AtomicU64::new(0),
            backspace_count: AtomicU64::new(0),
            mouse_click_count: AtomicU64::new(0),
            scroll_ticks: AtomicU64::new(0),
        })
    }

    /// Lock-free update of last input timestamp; skips the atomic write if the
    /// epoch second hasn't advanced (eliminates cache-line contention on 1000Hz mice).
    #[inline]
    pub fn touch(&self) {
        let now = Utc::now().timestamp().max(0) as u64;
        if self.last_input_epoch_secs.load(Ordering::Relaxed) != now {
            self.last_input_epoch_secs.store(now, Ordering::Relaxed);
        }
    }

    /// Seconds elapsed since the last recorded user input.
    #[inline]
    pub fn idle_secs(&self) -> i64 {
        let now = Utc::now().timestamp().max(0) as u64;
        let last = self.last_input_epoch_secs.load(Ordering::Relaxed);
        now.saturating_sub(last) as i64
    }

    /// Atomically drain and return accumulated input counters.
    pub fn take_snapshot(&self) -> InputSnapshot {
        InputSnapshot {
            keystrokes: self.keystroke_count.swap(0, Ordering::Relaxed) as i64,
            backspaces: self.backspace_count.swap(0, Ordering::Relaxed) as i64,
            mouse_clicks: self.mouse_click_count.swap(0, Ordering::Relaxed) as i64,
            scroll_ticks: self.scroll_ticks.swap(0, Ordering::Relaxed) as i64,
        }
    }

    #[inline]
    pub fn inc_keystroke(&self, is_backspace: bool) {
        self.keystroke_count.fetch_add(1, Ordering::Relaxed);
        if is_backspace {
            self.backspace_count.fetch_add(1, Ordering::Relaxed);
        }
        self.touch();
    }

    #[inline]
    pub fn inc_mouse_click(&self) {
        self.mouse_click_count.fetch_add(1, Ordering::Relaxed);
        self.touch();
    }

    #[inline]
    pub fn add_scroll(&self, ticks: u64) {
        if ticks > 0 {
            self.scroll_ticks.fetch_add(ticks, Ordering::Relaxed);
            self.touch();
        }
    }
}

/// Start platform-appropriate background input monitoring.
pub fn spawn_input_monitor(metrics: Arc<InputMetrics>) {
    #[cfg(target_os = "linux")]
    spawn_linux_evdev_monitor(metrics);

    #[cfg(not(target_os = "linux"))]
    spawn_rdev_monitor(metrics);
}

#[cfg(target_os = "linux")]
fn spawn_linux_evdev_monitor(metrics: Arc<InputMetrics>) {
    use evdev::{InputEventKind, Key, RelativeAxisType};
    use std::collections::HashSet;
    use std::path::PathBuf;
    use std::sync::Mutex;

    let active_paths: Arc<Mutex<HashSet<PathBuf>>> = Arc::new(Mutex::new(HashSet::new()));

    tokio::spawn(async move {
        let mut scan_interval = tokio::time::interval(std::time::Duration::from_secs(30));
        let mut logged_permission_hint = false;

        loop {
            scan_interval.tick().await;

            let mut found_any_device = false;
            for (path, dev) in evdev::enumerate() {
                found_any_device = true;

                // Only attach to keyboards and pointer devices (skip power buttons, audio jacks, etc.)
                let has_keyboard_or_mouse_keys = dev.supported_keys().is_some_and(|keys| {
                    keys.contains(Key::KEY_A)
                        || keys.contains(Key::KEY_ENTER)
                        || keys.contains(Key::BTN_LEFT)
                });
                let has_pointer_axes = dev.supported_relative_axes().is_some_and(|axes| {
                    axes.contains(RelativeAxisType::REL_X)
                        || axes.contains(RelativeAxisType::REL_WHEEL)
                });

                if !has_keyboard_or_mouse_keys && !has_pointer_axes {
                    continue;
                }

                {
                    let mut set = active_paths.lock().unwrap();
                    if set.contains(&path) {
                        continue;
                    }
                    set.insert(path.clone());
                }

                let dev_name = dev.name().unwrap_or("unknown").to_string();
                match dev.into_event_stream() {
                    Ok(mut stream) => {
                        log::info!("Attached async evdev monitor: {} ({})", dev_name, path.display());
                        let metrics = Arc::clone(&metrics);
                        let active_paths = Arc::clone(&active_paths);
                        let path_clone = path.clone();

                        tokio::spawn(async move {
                            while let Ok(ev) = stream.next_event().await {
                                match ev.kind() {
                                    InputEventKind::Key(key) if ev.value() == 1 => {
                                        if is_mouse_button(key) {
                                            metrics.inc_mouse_click();
                                        } else {
                                            metrics.inc_keystroke(key == Key::KEY_BACKSPACE);
                                        }
                                    }
                                    InputEventKind::RelAxis(
                                        RelativeAxisType::REL_WHEEL | RelativeAxisType::REL_HWHEEL,
                                    ) => {
                                        metrics.add_scroll(ev.value().unsigned_abs() as u64);
                                    }
                                    InputEventKind::RelAxis(
                                        RelativeAxisType::REL_X | RelativeAxisType::REL_Y,
                                    )
                                    | InputEventKind::AbsAxis(_) => {
                                        metrics.touch();
                                    }
                                    _ => {}
                                }
                            }
                            log::debug!("Detached evdev device: {}", path_clone.display());
                            active_paths.lock().unwrap().remove(&path_clone);
                        });
                    }
                    Err(e) => {
                        log::debug!("Could not open async evdev stream for {}: {}", path.display(), e);
                        active_paths.lock().unwrap().remove(&path);
                    }
                }
            }

            if !found_any_device && !logged_permission_hint {
                log::warn!(
                    "No /dev/input/event* devices accessible. Add your user to the 'input' group \
                     (sudo usermod -aG input $USER) for native Wayland keystroke/click/idle tracking."
                );
                logged_permission_hint = true;
            }
        }
    });
}

#[cfg(target_os = "linux")]
#[inline]
fn is_mouse_button(key: evdev::Key) -> bool {
    matches!(
        key,
        evdev::Key::BTN_LEFT
            | evdev::Key::BTN_RIGHT
            | evdev::Key::BTN_MIDDLE
            | evdev::Key::BTN_SIDE
            | evdev::Key::BTN_EXTRA
            | evdev::Key::BTN_FORWARD
            | evdev::Key::BTN_BACK
    )
}

#[cfg(not(target_os = "linux"))]
fn spawn_rdev_monitor(metrics: Arc<InputMetrics>) {
    use rdev::{listen, EventType};

    std::thread::spawn(move || {
        let callback = move |event: rdev::Event| match event.event_type {
            EventType::KeyPress(key) => {
                metrics.inc_keystroke(key == rdev::Key::Backspace);
            }
            EventType::ButtonPress(_) => {
                metrics.inc_mouse_click();
            }
            EventType::Wheel { delta_x, delta_y } => {
                metrics.add_scroll((delta_x.unsigned_abs() + delta_y.unsigned_abs()) as u64);
            }
            EventType::MouseMove { .. } => {
                metrics.touch();
            }
            _ => {}
        };
        if let Err(err) = listen(callback) {
            log::error!("rdev input monitor error: {:?}", err);
        }
    });
}
