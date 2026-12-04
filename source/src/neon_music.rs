use cairo::{Context, Surface};
use drm::control::ClipRect;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

const TRACK_LEFT: f64 = 0.265;
const TRACK_RIGHT: f64 = 0.805;
const SEEK_TOP: f64 = 0.79;
const HELPER: &str = "/usr/local/libexec/neon-music-backend.py";

pub fn spawn() -> Option<Child> {
    Command::new("/usr/bin/python3")
        .args(["-I", HELPER])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| eprintln!("NEON music backend: {error}"))
        .ok()
}

#[derive(Default)]
struct State {
    status: String,
    title: String,
    artist: String,
    bars: [u8; 12],
    position: f64,
    duration: f64,
    can_seek: bool,
    track_time: Option<Instant>,
    spectrum_available: bool,
}

pub struct Music {
    commands: mpsc::SyncSender<String>,
    updates: mpsc::Receiver<String>,
    visible: bool,
    idle: bool,
    style: u8,
    audio: [String; 3],
    phase: f64,
    state: State,
    tapped: Option<(usize, Instant)>,
    smoothed: [f64; 12],
    last_frame: Instant,
    last_audio: Instant,
    preview: Option<f64>,
}

impl Music {
    pub fn new(mut child: Child) -> Self {
        let mut input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (commands, inbox) = mpsc::sync_channel(32);
        let (outbox, updates) = mpsc::channel();
        std::thread::spawn(move || {
            for command in inbox {
                if writeln!(input, "{command}").is_err() {
                    break;
                }
            }
        });
        std::thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                if outbox.send(line).is_err() {
                    break;
                }
            }
            let _ = child.wait();
        });
        Self {
            commands, updates, visible: false, idle: false, style: 0,
            audio: Default::default(), phase: 0.0, state: State::default(), tapped: None,
            smoothed: [0.0; 12], last_frame: Instant::now(), last_audio: Instant::now(),
            preview: None,
        }
    }

    pub fn show(&mut self, visible: bool, idle: bool) {
        if self.visible != visible || self.idle != idle {
            self.idle = idle;
            self.visible = visible;
            self.state = State::default();
            self.tapped = None;
            self.smoothed = [0.0; 12];
            self.preview = None;
            self.command(if !visible { "hide" } else if idle { "idle" } else { "show" });
        }
    }

    pub fn refresh(&mut self, now: Instant) -> bool {
        let mut changed = false;
        for update in self.updates.try_iter() {
            let mut fields = update.split('\t');
            let kind = fields.next();
            if kind == Some("audio") {
                for label in &mut self.audio {
                    *label = fields.next().unwrap_or("").into();
                }
                changed = true;
                continue;
            }
            if !self.visible {
                continue;
            }
            match kind {
                Some("track") => {
                    self.state.status = fields.next().unwrap_or("").into();
                    self.state.title = fields.next().unwrap_or("").into();
                    self.state.artist = fields.next().unwrap_or("").into();
                    self.state.position = fields.next().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) as f64 / 1e6;
                    self.state.duration = fields.next().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) as f64 / 1e6;
                    self.state.can_seek = fields.next() == Some("1");
                    self.state.track_time = Some(now);
                }
                Some("bars") => {
                    let mut bars = [0; 12];
                    let mut valid = true;
                    for bar in &mut bars {
                        if let Some(value) = fields.next().and_then(|v| v.parse::<u8>().ok()) {
                            *bar = value.min(100);
                        } else {
                            valid = false;
                            break;
                        }
                    }
                    self.last_audio = now;
                    self.state.spectrum_available = valid;
                    self.state.bars = if valid { bars } else { [0; 12] };
                }
                _ => continue,
            }
            changed = true;
        }
        if self.tapped.is_some_and(|(_, end)| now >= end) {
            self.tapped = None;
            changed = true;
        }
        let dt = now.saturating_duration_since(self.last_frame).as_secs_f64().min(0.1);
        self.last_frame = now;
        if self.visible {
            if self.playing() && self.style == 2 {
                self.phase = (self.phase + dt * 0.8) % 2.0;
                changed = true;
            }
            for (level, target) in self.smoothed.iter_mut().zip(self.state.bars) {
                let target = if now.saturating_duration_since(self.last_audio).as_millis() < 450 {
                    f64::from(target)
                } else { 0.0 };
                let response = if target > *level { 0.045 } else { 0.16 };
                let delta = (target - *level) * (1.0 - (-dt / response).exp());
                *level += delta;
                changed |= delta.abs() > 0.04;
            }
        }
        changed || self.tapped.is_some() || self.preview.is_some()
            || (self.visible && self.state.duration > 0.0 && self.state.status == "playing")
    }

    pub fn touch(&mut self, x: f64, width: f64, now: Instant) -> bool {
        let relative = x / width;
        if (0.82..1.0).contains(&relative) {
            self.style = (self.style + 1) % 3;
            return true;
        }
        if !(0.0..0.25).contains(&relative) {
            return false;
        }
        let index = (relative * 12.0).floor() as usize;
        self.command(["prev", "toggle", "next"][index]);
        self.tapped = Some((index, now + Duration::from_millis(220)));
        true
    }

    pub fn command(&self, command: &str) {
        let _ = self.commands.try_send(command.to_owned());
    }

    pub fn begin_seek(&mut self, x: f64, y: f64, width: f64, height: f64) -> bool {
        if !self.state.can_seek || self.state.duration <= 0.0 || y < height * SEEK_TOP
            || !(width * TRACK_LEFT..=width * TRACK_RIGHT).contains(&x)
        {
            return false;
        }
        self.move_seek(x, width);
        true
    }

    pub fn move_seek(&mut self, x: f64, width: f64) {
        self.preview = Some(((x / width - TRACK_LEFT) / (TRACK_RIGHT - TRACK_LEFT)).clamp(0.0, 1.0));
    }

    pub fn finish_seek(&mut self, commit: bool) {
        if let Some(fraction) = self.preview.take() {
            if commit && self.state.can_seek {
                self.command(&format!("seek {}", (fraction * 1000.0).round() as u16));
            }
        }
    }

    pub fn draw(&self, surface: &Surface, width: u16, height: u16, now: Instant) -> Vec<ClipRect> {
        let c = Context::new(surface).unwrap();
        let (w, h) = (f64::from(width), f64::from(height));
        c.translate(h, 0.0);
        c.rotate(std::f64::consts::FRAC_PI_2);
        c.set_source_rgb(0.025, 0.035, 0.06);
        c.paint().unwrap();
        c.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
        let play = if self.state.status == "playing" { "Ⅱ" } else { "▶" };
        for (i, name) in ["‹‹", play, "››"].iter().enumerate() {
            let cell = w / 12.0;
            let x = i as f64 * cell;
            let glow = self.tapped.filter(|(index, _)| *index == i)
                .map_or(0.0, |(_, end)| end.saturating_duration_since(now).as_secs_f64());
            c.set_source_rgb(0.08, 0.15 + glow, 0.22 + glow);
            c.rectangle(x + 4.0, h * 0.14, cell - 8.0, h * 0.72);
            c.fill().unwrap();
            c.set_source_rgb(0.43, 0.93, 1.0);
            c.set_font_size(h * 0.42);
            let ext = c.text_extents(name).unwrap();
            c.move_to(x + (cell - ext.width()) / 2.0 - ext.x_bearing(),
                      (h - ext.height()) / 2.0 - ext.y_bearing());
            c.show_text(name).unwrap();
        }
        let title = if self.state.title.is_empty() { "NO TRACK" } else { &self.state.title };
        let detail = if self.state.artist.is_empty() { "MUSIC" } else { &self.state.artist };
        let left = w * TRACK_LEFT;
        let track = w * (TRACK_RIGHT - TRACK_LEFT);
        let text_width = if self.state.duration > 0.0 { track * 0.74 } else { track };
        c.set_source_rgb(0.92, 0.96, 1.0);
        line(&c, title, left, h * 0.40, text_width, h * 0.41);
        c.set_source_rgb(0.55, 0.75, 0.83);
        line(&c, detail, left, h * 0.73, text_width, h * 0.31);
        if self.state.duration > 0.0 {
            let position = self.state.position + if self.state.status == "playing" {
                self.state.track_time.map_or(0.0, |last| now.saturating_duration_since(last).as_secs_f64())
            } else { 0.0 };
            let fraction = self.preview.unwrap_or((position / self.state.duration).clamp(0.0, 1.0));
            let clock = |seconds: f64| {
                let seconds = seconds as u64;
                if seconds >= 3600 {
                    format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
                } else {
                    format!("{}:{:02}", seconds / 60, seconds % 60)
                }
            };
            let rail_y = h * 0.90;
            let rail_height = h * 0.085;
            c.set_source_rgb(0.16, 0.25, 0.34);
            c.rectangle(left, rail_y, track, rail_height);
            c.fill().unwrap();
            c.set_source_rgb(0.33, 0.91, 1.0);
            c.rectangle(left, rail_y, track * fraction, rail_height);
            c.fill().unwrap();
            if self.state.can_seek {
                c.arc(left + track * fraction, rail_y + rail_height / 2.0,
                      h * 0.085, 0.0, std::f64::consts::TAU);
                c.fill().unwrap();
            }
            let times = format!("{} / {}", clock(fraction * self.state.duration), clock(self.state.duration));
            c.set_source_rgb(0.73, 0.93, 1.0);
            line(&c, &times, left + track * 0.77, h * 0.67, track * 0.23, h * 0.39);
        }
        if self.state.spectrum_available {
            self.spectrum(&c, w * 0.82, h * 0.06, w * 0.17, h * 0.73);
        } else {
            c.set_source_rgb(0.55, 0.75, 0.83);
            line(&c, "NO AUDIO", w * 0.82, h * 0.49, w * 0.17, h * 0.22);
        }
        c.set_source_rgb(0.52, 0.74, 0.83);
        line(&c, ["BARS", "WAVE", "KITT"][usize::from(self.style)],
             w * 0.82, h * 0.95, w * 0.17, h * 0.16);
        vec![ClipRect::new(0, 0, height, width)]
    }
    pub fn playing(&self) -> bool {
        self.state.status == "playing"
    }

    pub fn spectrum(&self, c: &Context, x: f64, y: f64, w: f64, h: f64) {
        match self.style {
            1 => {
                c.set_source_rgb(0.36, 0.88, 1.0);
                c.set_line_width(2.5);
                let middle = y + h / 2.0;
                c.move_to(x, middle);
                for (index, value) in self.smoothed.iter().enumerate() {
                    let previous = x + index as f64 * w / 12.0;
                    let next = previous + w / 12.0;
                    let amplitude = *value / 100.0 * h * 0.48;
                    let peak = middle + if index % 2 == 0 { -amplitude } else { amplitude };
                    let midpoint = (previous + next) / 2.0;
                    c.curve_to(previous + w / 48.0, middle, midpoint - w / 48.0, peak, midpoint, peak);
                    c.curve_to(midpoint + w / 48.0, peak, next - w / 48.0, middle, next, middle);
                }
                c.stroke().unwrap();
            }
            2 => {
                let head = 1.0 - (self.phase - 1.0).abs();
                let bass = self.smoothed[..3].iter().sum::<f64>() / 300.0;
                let level = self.smoothed.iter().copied().fold(0.0, f64::max);
                for index in 0..32 {
                    let position = f64::from(index) / 31.0;
                    let distance = (position - head).abs();
                    let glow = (-distance * 22.0).exp() * (0.28 + 0.72 * bass)
                        * (level / 15.0).clamp(0.0, 1.0);
                    c.set_source_rgb(0.065 + glow * 0.93, 0.016 + glow * 0.20, 0.025 + glow * 0.12);
                    c.rectangle(x + f64::from(index) * w / 32.0, y + h * 0.34, w / 40.0, h * 0.32);
                    c.fill().unwrap();
                }
            }
            _ => {
                let step = w / 12.0;
                for (index, value) in self.smoothed.iter().enumerate() {
                    let bar = (*value / 100.0 * h).max(2.0);
                    let t = index as f64 / 11.0;
                    c.set_source_rgb(0.20 + t * 0.53, 0.93 - t * 0.45, 1.0);
                    c.rectangle(x + index as f64 * step, y + h - bar, step * 0.65, bar);
                    c.fill().unwrap();
                }
            }
        }
    }

    pub fn audio_menu(&self, surface: &Surface, width: u16, height: u16) -> Vec<ClipRect> {
        let c = Context::new(surface).unwrap();
        let (w, h) = (f64::from(width), f64::from(height));
        c.translate(h, 0.0);
        c.rotate(std::f64::consts::FRAC_PI_2);
        c.set_source_rgb(0.012, 0.019, 0.031);
        c.paint().unwrap();
        c.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
        let mic = match self.audio[2].as_str() {
            "muted" => "MUTED",
            "live" => "ON",
            _ => "—",
        };
        let items = [
            ("BACK", "", 0.0, 0.10),
            ("OUTPUT", self.audio[0].as_str(), 0.10, 0.36),
            ("INPUT", self.audio[1].as_str(), 0.46, 0.36),
            ("MIC", mic, 0.82, 0.18),
        ];
        for (label, detail, left, fraction) in items {
            let x = w * left;
            let cell = w * fraction;
            c.set_source_rgb(0.065, 0.13, 0.20);
            c.rectangle(x + 5.0, h * 0.12, cell - 10.0, h * 0.76);
            c.fill().unwrap();
            c.set_source_rgb(0.55, 0.90, 1.0);
            line(&c, label, x + 15.0, h * if detail.is_empty() { 0.60 } else { 0.38 },
                 cell - 30.0, h * 0.24);
            if !detail.is_empty() {
                if label == "MIC" && mic == "MUTED" {
                    c.set_source_rgb(1.0, 0.47, 0.50);
                } else {
                    c.set_source_rgb(0.91, 0.96, 1.0);
                }
                line(&c, detail, x + 15.0, h * 0.74, cell - 30.0, h * 0.28);
            }
        }
        vec![ClipRect::new(0, 0, height, width)]
    }

}

fn line(c: &Context, text: &str, x: f64, y: f64, width: f64, size: f64) {
    c.set_font_size(size);
    let mut display = text.to_owned();
    if c.text_extents(&display).unwrap().width() > width {
        while !display.is_empty() && c.text_extents(&format!("{display}…")).unwrap().width() > width {
            display.pop();
        }
        display.push('…');
    }
    c.move_to(x, y);
    c.show_text(&display).unwrap();
}

pub fn cpu_temperature() -> Option<i32> {
    for entry in fs::read_dir("/sys/class/hwmon").ok()?.flatten() {
        let dir = entry.path();
        if !fs::read_to_string(dir.join("name")).is_ok_and(|name| name.trim() == "coretemp") {
            continue;
        }
        for sensor in fs::read_dir(&dir).ok()?.flatten() {
            let name = sensor.file_name();
            let Some(stem) = name.to_str().and_then(|name| name.strip_suffix("_label")) else {
                continue;
            };
            if !fs::read_to_string(sensor.path()).is_ok_and(|s| s.starts_with("Package id ")) {
                continue;
            }
            let Some(value) = fs::read_to_string(dir.join(format!("{stem}_input")))
                .ok().and_then(|s| s.trim().parse::<i32>().ok()) else {
                continue;
            };
            if (0..=130_000).contains(&value) {
                return Some((value + 500) / 1000);
            }
        }
    }
    None
}

pub fn graph_header(c: &Context, cpu: bool, left: f64, y: f64, width: f64, height: f64, temp: Option<i32>) {
    c.save().unwrap();
    c.translate(left + width * 0.045, y + height * 0.17);
    c.scale(height * 0.043, height * 0.043);
    c.set_line_width(0.85);
    if cpu {
        c.set_source_rgb(0.25, 0.9, 1.0);
        c.rectangle(3.0, 3.0, 9.0, 9.0);
        for pin in [4.5, 7.5, 10.5] {
            c.move_to(pin, 0.5); c.line_to(pin, 3.0);
            c.move_to(pin, 12.0); c.line_to(pin, 14.5);
            c.move_to(0.5, pin); c.line_to(3.0, pin);
            c.move_to(12.0, pin); c.line_to(14.5, pin);
        }
        c.stroke().unwrap();
    } else {
        c.set_source_rgb(0.94, 0.4, 1.0);
        c.rectangle(0.0, 3.0, 24.0, 9.0);
        c.stroke().unwrap();
        for pin in 0..5 {
            c.rectangle(3.0 + f64::from(pin) * 4.0, 12.0, 1.5, 2.0);
        }
        for chip in 0..3 {
            c.rectangle(3.0 + f64::from(chip) * 7.0, 5.0, 4.0, 4.0);
        }
        c.fill().unwrap();
    }
    c.restore().unwrap();
    let (label, x) = if cpu {
        c.set_source_rgb(0.48, 0.94, 1.0);
        (temp.map_or_else(|| "— °C".to_owned(), |temp| format!("{temp} °C")), 0.15)
    } else {
        c.set_source_rgb(0.97, 0.60, 1.0);
        ("RAM".to_owned(), 0.17)
    };
    c.save().unwrap();
    line(c, &label, left + width * x, y + height * 0.73, width * 0.22, height * 0.55);
    c.restore().unwrap();
}
