use cairo::Context;
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, Command, Stdio},
    sync::{mpsc, Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Volume,
    Screen,
    Keyboard,
}

impl Control {
    fn name(self) -> &'static str {
        match self {
            Self::Volume => "volume",
            Self::Screen => "screen",
            Self::Keyboard => "keyboard",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Volume => "VOLUME",
            Self::Screen => "DISPLAY",
            Self::Keyboard => "KEYBOARD",
        }
    }

    fn minimum(self) -> u8 {
        if self == Self::Screen { 5 } else { 0 }
    }
}

pub fn spawn_backend() -> Option<Child> {
    Command::new("/usr/bin/python3")
        .args(["-I", "/usr/local/libexec/neon-controls-backend.py"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| eprintln!("NEON controls backend: {error}"))
        .ok()
}

type Request = (u64, Control, Option<u8>);
type Reply = (u64, Option<u8>);

pub struct Backend {
    pending: Arc<(Mutex<Option<Request>>, Condvar)>,
    replies: mpsc::Receiver<Reply>,
}

impl Backend {
    pub fn new(mut child: Child) -> Self {
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let pending = Arc::new((Mutex::new(None::<Request>), Condvar::new()));
        let queue = Arc::clone(&pending);
        let (sender, replies) = mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            loop {
                let (id, control, value) = {
                    let (lock, ready) = &*queue;
                    let mut item = ready.wait_while(lock.lock().unwrap(), |item| item.is_none()).unwrap();
                    item.take().unwrap()
                };
                let value = value.map_or_else(|| "?".to_owned(), |value| value.to_string());
                line.clear();
                let result = writeln!(input, "{} {}", control.name(), value)
                    .and_then(|_| output.read_line(&mut line));
                let parsed = line.trim().parse::<u8>().ok().filter(|value| *value <= 100);
                if sender.send((id, parsed)).is_err() || !matches!(result, Ok(n) if n > 0) {
                    break;
                }
            }
            drop(input);
            let _ = child.wait();
        });
        Self { pending, replies }
    }

    fn request(&self, request: Request) {
        let (lock, ready) = &*self.pending;
        *lock.lock().unwrap() = Some(request);
        ready.notify_one();
    }
}

#[derive(Clone, Copy)]
pub enum Overlay {
    Slider {
        control: Control,
        level: Option<u8>,
        failed: bool,
        expires: Instant,
    },
    Timer { expires: Instant },
}

#[derive(Default)]
pub struct Panel {
    pub overlay: Option<Overlay>,
    pub timer_end: Option<Instant>,
    pub flash: Option<(usize, usize, Instant)>,
    completion_end: Option<Instant>,
    sequence: u64,
}

fn label(c: &Context, value: &str, center: f64, baseline: f64) {
    let ext = c.text_extents(value).unwrap();
    c.move_to(center - ext.x_bearing() - ext.width() / 2.0, baseline);
    c.show_text(value).unwrap();
}

fn track(width: f64) -> (f64, f64) {
    (width * 0.23, width * 0.83)
}

fn position_to_level(control: Control, x: f64, width: f64) -> u8 {
    let (left, right) = track(width);
    let fraction = ((x - left) / (right - left)).clamp(0.0, 1.0);
    let min = f64::from(control.minimum());
    (min + fraction * (100.0 - min)).round() as u8
}

impl Panel {
    pub fn open_slider(&mut self, control: Control, backend: &Backend, now: Instant) {
        self.sequence += 1;
        self.overlay = Some(Overlay::Slider {
            control,
            level: None,
            failed: false,
            expires: now + Duration::from_secs(3),
        });
        backend.request((self.sequence, control, None));
    }

    pub fn drag(&mut self, x: f64, width: f64, backend: &Backend, now: Instant) {
        if let Some(Overlay::Slider { control, level, failed, expires }) = &mut self.overlay {
            *expires = now + Duration::from_secs(3);
            let value = position_to_level(*control, x, width);
            if *level != Some(value) || *failed {
                *level = Some(value);
                *failed = false;
                self.sequence += 1;
                backend.request((self.sequence, *control, Some(value)));
            }
        }
    }

    pub fn select(&mut self, x: f64, width: f64, now: Instant) {
        let item = ((x / width * 5.0).floor() as usize).min(4);
        match item {
            0 => self.close(),
            1..=3 => {
                self.timer_end = Some(now + Duration::from_secs([10, 25, 50][item - 1] * 60));
                self.completion_end = None;
                self.close();
            }
            _ => {
                self.timer_end = None;
                self.completion_end = None;
                self.close();
            }
        }
    }

    pub fn close(&mut self) {
        self.overlay = None;
        self.sequence += 1;
    }

    pub fn tick(&mut self, now: Instant, held: bool, backend: Option<&Backend>) -> bool {
        let mut redraw = false;
        if let Some(backend) = backend {
            loop {
                match backend.replies.try_recv() {
                    Ok((id, value)) if id == self.sequence => {
                        if let Some(Overlay::Slider { level, failed, .. }) = &mut self.overlay {
                            *level = value;
                            *failed = value.is_none();
                            redraw = true;
                        }
                    }
                    Ok(_) => {}
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        if let Some(Overlay::Slider { failed, .. }) = &mut self.overlay {
                            redraw |= !*failed;
                            *failed = true;
                        }
                        break;
                    }
                }
            }
        }
        let expires = self.overlay.map(|overlay| match overlay {
            Overlay::Slider { expires, .. } | Overlay::Timer { expires } => expires,
        });
        if !held && expires.is_some_and(|end| now >= end) {
            self.close();
            redraw = true;
        }
        if self.timer_end.is_some_and(|end| now >= end) {
            self.timer_end = None;
            self.completion_end = Some(now + Duration::from_secs(4));
            redraw = true;
        }
        if self.completion_end.is_some_and(|end| now >= end) {
            self.completion_end = None;
            redraw = true;
        }
        if self.flash.is_some_and(|(_, _, end)| now >= end) {
            self.flash = None;
            redraw = true;
        }
        redraw
    }

    pub fn countdown(&self, now: Instant) -> Option<String> {
        if let Some(end) = self.timer_end {
            let seconds = (end.saturating_duration_since(now).as_millis() + 999) / 1000;
            return Some(format!("{:02}:{:02}", seconds / 60, seconds % 60));
        }
        self.completion_end.map(|_| "DONE".to_owned())
    }

    pub fn animating(&self) -> bool {
        self.flash.is_some() || self.completion_end.is_some()
    }

    pub fn timeout_ms(&self) -> i32 {
        if self.flash.is_some() || self.completion_end.is_some() {
            25
        } else if self.overlay.is_some() {
            50
        } else if self.timer_end.is_some() {
            200
        } else {
            10_000
        }
    }

    pub fn draw(&self, c: &Context, width: f64, height: f64, now: Instant) {
        if let Some(end) = self.completion_end {
            let elapsed = 4.0 - end.saturating_duration_since(now).as_secs_f64();
            let alpha = (1.0 + (elapsed * 13.0).cos()) * 0.18;
            c.set_source_rgba(0.0, 0.85, 1.0, alpha);
            c.rectangle(0.0, 0.0, width, 3.0);
            c.fill().unwrap();
        }
        let Some(overlay) = self.overlay else { return };
        c.set_source_rgb(0.025, 0.04, 0.07);
        c.paint().unwrap();
        c.set_font_size((height * 0.40).min(28.0));
        let baseline = height * 0.64;
        match overlay {
            Overlay::Slider { control, level, failed, .. } => {
                c.set_source_rgb(0.70, 0.89, 1.0);
                label(c, control.title(), width * 0.12, baseline);
                let status = if failed { "OFFLINE".to_owned() }
                    else { level.map_or_else(|| "…".to_owned(), |v| format!("{v}%")) };
                label(c, &status, width * 0.92, baseline);
                let (left, right) = track(width);
                let y = height / 2.0;
                c.set_line_width(5.0);
                c.set_line_cap(cairo::LineCap::Round);
                c.set_source_rgb(0.18, 0.25, 0.34);
                c.move_to(left, y);
                c.line_to(right, y);
                c.stroke().unwrap();
                if let Some(value) = level {
                    let min = f64::from(control.minimum());
                    let fraction = (f64::from(value).max(min) - min) / (100.0 - min);
                    let thumb = left + (right - left) * fraction;
                    c.set_source_rgb(0.22, 0.88, 1.0);
                    c.move_to(left, y);
                    c.line_to(thumb, y);
                    c.stroke().unwrap();
                    c.arc(thumb, y, height * 0.16, 0.0, std::f64::consts::TAU);
                    c.fill().unwrap();
                }
            }
            Overlay::Timer { .. } => {
                let last = if self.timer_end.is_some() { "STOP" } else { "CLOSE" };
                for (index, text) in ["BACK", "10 MIN", "25 MIN", "50 MIN", last].iter().enumerate() {
                    c.set_source_rgb(0.42, 0.91, 1.0);
                    label(c, text, width * (index as f64 + 0.5) / 5.0, baseline);
                }
            }
        }
    }

    pub fn flash_alpha(&self, layer: usize, button: usize, now: Instant) -> f64 {
        match self.flash {
            Some((l, b, end)) if l == layer && b == button =>
                0.26 * end.saturating_duration_since(now).as_secs_f64() / 0.22,
            _ => 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slider_is_bounded_and_screen_has_a_floor() {
        assert_eq!(position_to_level(Control::Screen, -100.0, 2000.0), 5);
        assert_eq!(position_to_level(Control::Keyboard, 5000.0, 2000.0), 100);
        assert_eq!(position_to_level(Control::Volume, 1060.0, 2000.0), 50);
    }

    #[test]
    fn timer_expires_and_clears_completion_indicator() {
        let now = Instant::now();
        let mut panel = Panel::default();
        panel.select(500.0, 1000.0, now);
        assert_eq!(panel.countdown(now).as_deref(), Some("25:00"));
        assert!(panel.tick(now + Duration::from_secs(1500), false, None));
        assert_eq!(panel.countdown(now).as_deref(), Some("DONE"));
        assert!(panel.tick(now + Duration::from_secs(1504), false, None));
        assert_eq!(panel.countdown(now), None);
    }
}
