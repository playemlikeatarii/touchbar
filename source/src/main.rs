use anyhow::{anyhow, Result};
use cairo::{Antialias, Context, Format, ImageSurface, Surface};
use chrono::{Local, Locale, Timelike, format::{StrftimeItems, Item as ChronoItem}};
use drm::control::ClipRect;
use freedesktop_icons::lookup;
use input::{
    event::{
        device::DeviceEvent,
        keyboard::{KeyState, KeyboardEvent, KeyboardEventTrait},
        touch::{TouchEvent, TouchEventPosition, TouchEventSlot},
        Event, EventTrait,
    },
    Device as InputDevice, Libinput, LibinputInterface,
};
use input_linux::{uinput::UInputHandle, EventKind, Key, SynchronizeKind};
use input_linux_sys::{input_event, input_id, timeval, uinput_setup};
use libc::{c_char, O_ACCMODE, O_RDONLY, O_RDWR, O_WRONLY};
use librsvg_rebind::{prelude::HandleExt, Handle, Rectangle};
use nix::{
    errno::Errno,
    sys::{
        epoll::{Epoll, EpollCreateFlags, EpollEvent, EpollFlags},
    },
};
use privdrop::PrivDrop;
use std::{
    cmp::min,
    collections::HashMap,
    fs::{self, File, OpenOptions},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{fs::OpenOptionsExt, io::OwnedFd},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use udev::MonitorBuilder;

mod backlight;
mod config;
mod neon_mode;
mod neon_controls;
mod neon_music;
mod neon_extra;
use neon_controls::{Control, Overlay, Panel};
mod display;
mod fonts;
mod pixel_shift;

use crate::config::ConfigManager;
use backlight::BacklightManager;
use config::{ButtonConfig, Config};
use display::DrmBackend;
use pixel_shift::{PixelShiftManager, PIXEL_SHIFT_WIDTH_PX};

const BUTTON_SPACING_PX: i32 = 16;
const BUTTON_COLOR_INACTIVE: f64 = 0.200;
const BUTTON_COLOR_ACTIVE: f64 = 0.400;
const ICON_SIZE: i32 = 48;
const TIMEOUT_MS: i32 = 10 * 1000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum BatteryState {
    NotCharging,
    Charging,
    Low,
}

struct BatteryImages {
    plain: Vec<Handle>,
    charging: Vec<Handle>,
    bolt: Handle,
}

#[derive(Eq, PartialEq, Copy, Clone)]
enum BatteryIconMode {
    Percentage,
    Icon,
    Both
}

impl BatteryIconMode {
    fn should_draw_icon(self) -> bool {
        self != BatteryIconMode::Percentage
    }
    fn should_draw_text(self) -> bool {
        self != BatteryIconMode::Icon
    }
}

enum ButtonImage {
    Text(String),
    Svg(Handle),
    Bitmap(ImageSurface),
    Time(Vec<ChronoItem<'static>>, Locale),
    Battery(String, BatteryIconMode, BatteryImages),
    Spacer,
}

struct Button {
    clock: bool,
    graph: Option<bool>,
    control: Option<Control>,
    image: ButtonImage,
    changed: bool,
    active: bool,
    action: Vec<Key>,
}

fn try_load_svg(path: &str) -> Result<ButtonImage> {
    Ok(ButtonImage::Svg(
        Handle::from_file(path)?.ok_or(anyhow!("failed to load image"))?,
    ))
}

fn try_load_png(path: impl AsRef<Path>) -> Result<ButtonImage> {
    let mut file = File::open(path)?;
    let surf = ImageSurface::create_from_png(&mut file)?;
    if surf.height() == ICON_SIZE && surf.width() == ICON_SIZE {
        return Ok(ButtonImage::Bitmap(surf));
    }
    let resized = ImageSurface::create(Format::ARgb32, ICON_SIZE, ICON_SIZE).unwrap();
    let c = Context::new(&resized).unwrap();
    c.scale(
        ICON_SIZE as f64 / surf.width() as f64,
        ICON_SIZE as f64 / surf.height() as f64,
    );
    c.set_source_surface(surf, 0.0, 0.0).unwrap();
    c.set_antialias(Antialias::Best);
    c.paint().unwrap();
    Ok(ButtonImage::Bitmap(resized))
}

fn try_load_image(name: impl AsRef<str>, theme: Option<impl AsRef<str>>) -> Result<ButtonImage> {
    let name = name.as_ref();
    let locations;

    // Load list of candidate locations
    if let Some(theme) = theme {
        // Freedesktop icons
        let theme = theme.as_ref();
        let candidates = vec![
            lookup(name)
                .with_cache()
                .with_theme(theme)
                .with_size(ICON_SIZE as u16)
                .force_svg()
                .find(),
            lookup(name)
                .with_cache()
                .with_theme(theme)
                .force_svg()
                .find(),
        ];

        // .flatten() removes `None` and unwraps `Some` values
        locations = candidates.into_iter().flatten().collect();
    } else {
        // Standard file icons
        locations = vec![
            PathBuf::from(format!("/etc/tiny-dfr/{name}.svg")),
            PathBuf::from(format!("/etc/tiny-dfr/{name}.png")),
            PathBuf::from(format!("/usr/share/tiny-dfr/{name}.svg")),
            PathBuf::from(format!("/usr/share/tiny-dfr/{name}.png")),
        ];
    };

    // Try to load each candidate
    let mut last_err = anyhow!("no suitable icon path was found"); // in case locations is empty

    for location in locations {
        let result = match location.extension().and_then(|s| s.to_str()) {
            Some("png") => try_load_png(&location),
            Some("svg") => try_load_svg(
                location
                    .to_str()
                    .ok_or(anyhow!("image path is not unicode"))?,
            ),
            _ => Err(anyhow!("invalid file extension")),
        };

        match result {
            Ok(image) => return Ok(image),
            Err(err) => {
                last_err = err.context(format!("while loading path {}", location.display()));
            }
        };
    }

    // if function hasn't returned by now, all sources have been exhausted
    Err(last_err.context(format!("failed loading all possible paths for icon {name}")))
}

fn find_battery_device() -> Option<String> {
    let power_supply_path = "/sys/class/power_supply";
    if let Ok(entries) = fs::read_dir(power_supply_path) {
        for entry in entries.flatten() {
            let dev_path = entry.path();
            let type_path = dev_path.join("type");
            if let Ok(typ) = fs::read_to_string(&type_path) {
                if typ.trim() == "Battery" {
                    if let Some(name) = dev_path.file_name().and_then(|n| n.to_str()) {
                        return Some(name.to_string());
                    }
                }
            }
        }
    }
    None
}

fn get_battery_state(battery: &str) -> (u32, BatteryState) {
    let status_path = format!("/sys/class/power_supply/{}/status", battery);
    let status = fs::read_to_string(&status_path)
        .unwrap_or_else(|_| "Unknown".to_string());

    #[cfg(target_arch = "x86_64")]
    let capacity = {
        let charge_now_path = format!("/sys/class/power_supply/{}/charge_now", battery);
        let charge_full_path = format!("/sys/class/power_supply/{}/charge_full", battery);
        let charge_now = fs::read_to_string(&charge_now_path)
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok());
        let charge_full = fs::read_to_string(&charge_full_path)
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok());
        match (charge_now, charge_full) {
            (Some(now), Some(full)) if full > 0.0 => ((now / full) * 100.0).round() as u32,
            _ => 100,
        }
    };

    #[cfg(target_arch = "aarch64")]
    let capacity = {
        let capacity_path = format!("/sys/class/power_supply/{}/capacity", battery);
        fs::read_to_string(&capacity_path)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(100)
    };

    let status = match status.trim() {
        "Charging" | "Full" => BatteryState::Charging,
        "Discharging" if capacity < 10 => BatteryState::Low,
        _ => BatteryState::NotCharging,
    };
    (capacity, status)
}

impl Button {
    fn with_config(cfg: ButtonConfig) -> Button {
        if let Some(text) = cfg.text {
            Button::new_text(text, cfg.action)
        } else if let Some(icon) = cfg.icon {
            Button::new_icon(&icon, cfg.theme, cfg.action)
        } else if let Some(time) = cfg.time {
            Button::new_time(cfg.action, &time, cfg.locale.as_deref())
        } else if let Some(battery_mode) = cfg.battery {
            if let Some(battery) = find_battery_device() {
                Button::new_battery(cfg.action, battery, battery_mode, cfg.theme)
            } else {
                Button::new_text("Battery N/A".to_string(), cfg.action)
            }
        } else {
            Button::new_spacer()
        }
    }
    fn new_spacer() -> Button {
        Button {
            clock: false,
            graph: None,
            control: None,
            action: vec![],
            active: false,
            changed: false,
            image: ButtonImage::Spacer,
        }
    }
    fn new_text(text: String, action: Vec<Key>) -> Button {
        Button {
            clock: false,
            graph: None,
            control: None,
            action,
            active: false,
            changed: false,
            image: ButtonImage::Text(text),
        }
    }
    fn new_icon(path: impl AsRef<str>, theme: Option<impl AsRef<str>>, action: Vec<Key>) -> Button {
        let path = path.as_ref();
        let image = try_load_image(path, theme).expect("failed to load icon");
        Button {
            clock: matches!(path, "neon-core-v4/clock-0" | "neon-core-v4/clock-1"),
            graph: match path {
                "neon-core-v4/graph-cpu-0" | "neon-core-v4/graph-cpu-1" => Some(true),
                "neon-core-v4/graph-ram-0" | "neon-core-v4/graph-ram-1" => Some(false),
                _ => None,
            },
            control: match path {
                "volume_down" | "volume_up" => Some(Control::Volume),
                "brightness_low" | "brightness_high" => Some(Control::Screen),
                "backlight_low" | "backlight_high" => Some(Control::Keyboard),
                _ => None,
            },
            action,
            image,
            active: false,
            changed: false,
        }
    }
    fn load_battery_image(icon: &str, theme: Option<impl AsRef<str>>) -> Handle {
        if let ButtonImage::Svg(svg) = try_load_image(icon, theme).unwrap() {
            return svg;
        }
        panic!("failed to load icon");
    }
    fn new_battery(action: Vec<Key>, battery: String, battery_mode: String, theme: Option<impl AsRef<str>>) -> Button {
        let bolt = Self::load_battery_image("bolt", theme.as_ref());
        let mut plain = Vec::new();
        let mut charging = Vec::new();
        for icon in [
            "battery_0_bar", "battery_1_bar", "battery_2_bar", "battery_3_bar",
            "battery_4_bar", "battery_5_bar", "battery_6_bar", "battery_full",
        ] {
            plain.push(Self::load_battery_image(icon, theme.as_ref()));
        }
        for icon in [
            "battery_charging_20", "battery_charging_30", "battery_charging_50",
            "battery_charging_60", "battery_charging_80",
            "battery_charging_90", "battery_charging_full",
        ] {
            charging.push(Self::load_battery_image(icon, theme.as_ref()));
        }
        let battery_mode = match battery_mode.as_str() {
            "icon" => BatteryIconMode::Icon,
            "percentage" => BatteryIconMode::Percentage,
            "both" => BatteryIconMode::Both,
            _ => panic!("invalid battery mode, accepted modes: icon, percentage, both"),
        };
        Button {
            clock: false,
            graph: None,
            control: None,
            action,
            active: false,
            changed: false,
            image: ButtonImage::Battery(battery, battery_mode, BatteryImages {
                plain, bolt, charging
            }),
        }
    }

    fn new_time(action: Vec<Key>, format: &str, locale_str: Option<&str>) -> Button {
        let format_str = if format == "24hr" {
            "%H:%M    %a %-e %b"
        } else if format == "12hr" {
            "%-l:%M %p    %a %-e %b"
        } else {
            format
        };

        let format_items = match StrftimeItems::new(format_str).parse_to_owned() {
            Ok(s) => s,
            Err(e) => panic!("Invalid time format, consult the configuration file for examples of correct ones: {e:?}"),
        };

        let locale = locale_str.and_then(|l| Locale::try_from(l).ok()).unwrap_or(Locale::POSIX);
        Button {
            clock: false,
            graph: None,
            control: None,
            action,
            active: false,
            changed: false,
            image: ButtonImage::Time(format_items, locale),
        }
    }
    fn needs_faster_refresh(&self) -> bool {
        match &self.image {
            ButtonImage::Time(items, _) =>
                items.iter().any(|item| {
                    use chrono::format::{Item, Numeric};
                    match item {
                        Item::Numeric(Numeric::Second, _) |
                        Item::Numeric(Numeric::Nanosecond, _) |
                        Item::Numeric(Numeric::Timestamp, _) => true,
                        _ => false,
                    }
                }),
            _ => false,
        }
    }
    fn render(
        &self,
        c: &Context,
        height: i32,
        button_left_edge: f64,
        button_width: u64,
        y_shift: f64,
    ) {
        match &self.image {
            ButtonImage::Text(text) => {
                let extents = c.text_extents(text).unwrap();
                c.move_to(
                    button_left_edge + (button_width as f64 / 2.0 - extents.width() / 2.0).round(),
                    y_shift + (height as f64 / 2.0 + extents.height() / 2.0).round(),
                );
                c.show_text(text).unwrap();
            }
            ButtonImage::Svg(svg) => {
                if self.graph.is_some() {
                    let width = button_width as f64;
                    c.save().unwrap();
                    c.translate(button_left_edge + width * 0.40, y_shift + f64::from(height) * 0.14);
                    c.scale(0.59, 0.78);
                    svg.render_document(c, &Rectangle::new(0.0, 0.0, width, f64::from(height) - 8.0))
                        .unwrap();
                    c.restore().unwrap();
                    return;
                }
                let x =
                    button_left_edge + (button_width as f64 / 2.0 - (ICON_SIZE / 2) as f64).round();
                let y = y_shift + ((height as f64 - ICON_SIZE as f64) / 2.0).round();

                svg.render_document(c, &Rectangle::new(x, y, ICON_SIZE as f64, ICON_SIZE as f64))
                    .unwrap();
            }
            ButtonImage::Bitmap(surf) => {
                let x =
                    button_left_edge + (button_width as f64 / 2.0 - (ICON_SIZE / 2) as f64).round();
                let y = y_shift + ((height as f64 - ICON_SIZE as f64) / 2.0).round();
                c.set_source_surface(surf, x, y).unwrap();
                c.rectangle(x, y, ICON_SIZE as f64, ICON_SIZE as f64);
                c.fill().unwrap();
            }
            ButtonImage::Time(format, locale) => {
                let current_time = Local::now();
                let formatted_time = current_time.format_localized_with_items(format.iter(), *locale).to_string();
                let time_extents = c.text_extents(&formatted_time).unwrap();
                c.move_to(
                    button_left_edge + (button_width as f64 / 2.0 - time_extents.width() / 2.0).round(),
                    y_shift + (height as f64 / 2.0 + time_extents.height() / 2.0).round()
                );
                c.show_text(&formatted_time).unwrap();
            }
            ButtonImage::Battery(battery, battery_mode, icons) => {
                let (capacity, state) = get_battery_state(battery);
                let icon = if battery_mode.should_draw_icon() {
                    Some(match state {
                        BatteryState::Charging => match capacity {
                            0..=20 => &icons.charging[0],
                            21..=30 => &icons.charging[1],
                            31..=50 => &icons.charging[2],
                            51..=60 => &icons.charging[3],
                            61..=80 => &icons.charging[4],
                            81..=99 => &icons.charging[5],
                            _ => &icons.charging[6],
                        },
                        _ => match capacity {
                            0 => &icons.plain[0],
                            1..=20 => &icons.plain[1],
                            21..=30 => &icons.plain[2],
                            31..=50 => &icons.plain[3],
                            51..=60 => &icons.plain[4],
                            61..=80 => &icons.plain[5],
                            81..=99 => &icons.plain[6],
                            _ => &icons.plain[7],
                        },
                    })
                } else if state == BatteryState::Charging {
                    Some(&icons.bolt)
                } else {
                    None
                };
                let percent_str = format!("{:.0}%", capacity);
                let extents = c.text_extents(&percent_str).unwrap();
                let mut width = extents.width();
                let mut text_offset = 0;
                if let Some(svg) = icon {
                    if !battery_mode.should_draw_text() {
                        width = ICON_SIZE as f64;
                    } else {
                        width += ICON_SIZE as f64;
                    }
                    text_offset = ICON_SIZE;
                    let x =
                        button_left_edge + (button_width as f64 / 2.0 - width / 2.0).round();
                    let y = y_shift + ((height as f64 - ICON_SIZE as f64) / 2.0).round();

                    svg.render_document(c, &Rectangle::new(x, y, ICON_SIZE as f64, ICON_SIZE as f64))
                        .unwrap();
                }
                if battery_mode.should_draw_text() {
                    c.move_to(
                        button_left_edge + (button_width as f64 / 2.0 - width / 2.0 + text_offset as f64).round(),
                        y_shift + (height as f64 / 2.0 + extents.height() / 2.0).round(),
                    );
                    c.show_text(&percent_str).unwrap();
                }
            }
            ButtonImage::Spacer => (),
        }
    }
    fn set_active<F>(&mut self, uinput: &mut UInputHandle<F>, active: bool)
    where
        F: AsRawFd,
    {
        if self.active != active {
            self.active = active;
            self.changed = true;

            toggle_keys(uinput, &self.action, active as i32);
        }
    }
    fn set_background_color(&self, c: &Context, color: f64) {
        if let ButtonImage::Battery(battery, _, _) = &self.image {
            let (_, state) = get_battery_state(battery);
            match state {
                BatteryState::NotCharging => c.set_source_rgb(color, color, color),
                BatteryState::Charging => c.set_source_rgb(0.0, color, 0.0),
                BatteryState::Low => c.set_source_rgb(color, 0.0, 0.0),
            }
        } else {
            c.set_source_rgb(color, color, color);
        }
    }
}

#[derive(Default)]
pub struct FunctionLayer {
    displays_time: bool,
    displays_battery: bool,
    buttons: Vec<(usize, Button)>,
    virtual_button_count: usize,
    faster_refresh: bool,
}

impl FunctionLayer {
    fn with_config(cfg: Vec<ButtonConfig>) -> FunctionLayer {
        if cfg.is_empty() {
            panic!("Invalid configuration, layer has 0 buttons");
        }

        let mut virtual_button_count = 0;
        let displays_time = cfg.iter().any(|cfg| cfg.time.is_some());
        let displays_battery = cfg.iter().any(|cfg| cfg.battery.is_some());
        let buttons = cfg
            .into_iter()
            .scan(&mut virtual_button_count, |state, cfg| {
                let i = **state;
                let mut stretch = cfg.stretch.unwrap_or(1);
                if stretch < 1 {
                    println!("Stretch value must be at least 1, setting to 1.");
                    stretch = 1;
                }
                **state += stretch;
                Some((i, Button::with_config(cfg)))
            })
            .collect::<Vec<_>>();
        let faster_refresh = buttons.iter().any(|(_, b)| b.needs_faster_refresh());
        FunctionLayer {
            displays_time,
            displays_battery,
            buttons,
            virtual_button_count,
            faster_refresh,
        }
    }
    fn draw(
        &mut self,
        config: &Config,
        width: i32,
        height: i32,
        surface: &Surface,
        pixel_shift: (f64, f64),
        complete_redraw: bool,
        layer: usize,
        panel: &Panel,
        countdown: Option<&str>,
        temperature: Option<i32>,
        now: Instant,
    ) -> Vec<ClipRect> {
        let c = Context::new(surface).unwrap();
        let mut modified_regions = if complete_redraw {
            vec![ClipRect::new(0, 0, height as u16, width as u16)]
        } else {
            Vec::new()
        };
        c.translate(height as f64, 0.0);
        c.rotate((90.0f64).to_radians());
        let pixel_shift_width = if config.enable_pixel_shift {
            PIXEL_SHIFT_WIDTH_PX
        } else {
            0
        };
        let virtual_button_width = ((width - pixel_shift_width as i32)
            - (BUTTON_SPACING_PX * (self.virtual_button_count - 1) as i32))
            as f64
            / self.virtual_button_count as f64;
        let radius = 8.0f64;
        let bot = (height as f64) * 0.15;
        let top = (height as f64) * 0.85;
        let (pixel_shift_x, pixel_shift_y) = pixel_shift;

        if complete_redraw {
            c.set_source_rgb(0.0, 0.0, 0.0);
            c.paint().unwrap();
        }
        c.set_font_face(&config.font_face);
        c.set_font_size(32.0);

        for i in 0..self.buttons.len() {
            let end = if i + 1 < self.buttons.len() {
                self.buttons[i + 1].0
            } else {
                self.virtual_button_count
            };
            let (start, button) = &mut self.buttons[i];
            let start = *start;

            if !button.changed && !complete_redraw {
                continue;
            };

            let left_edge = (start as f64 * (virtual_button_width + BUTTON_SPACING_PX as f64))
                .floor()
                + pixel_shift_x
                + (pixel_shift_width / 2) as f64;

            let button_width = virtual_button_width
                + ((end - start - 1) as f64 * (virtual_button_width + BUTTON_SPACING_PX as f64))
                    .floor();

            let color = if button.active {
                BUTTON_COLOR_ACTIVE
            } else if config.show_button_outlines {
                BUTTON_COLOR_INACTIVE
            } else {
                0.0
            };
            if !complete_redraw {
                c.set_source_rgb(0.0, 0.0, 0.0);
                c.rectangle(
                    left_edge,
                    bot - radius,
                    button_width,
                    top - bot + radius * 2.0,
                );
                c.fill().unwrap();
            }
            if !matches!(button.image, ButtonImage::Spacer) {
                button.set_background_color(&c, color);
                // draw box with rounded corners
                c.new_sub_path();
                let left = left_edge + radius;
                let right = (left_edge + button_width.ceil()) - radius;
                c.arc(
                    right,
                    bot,
                    radius,
                    (-90.0f64).to_radians(),
                    (0.0f64).to_radians(),
                );
                c.arc(
                    right,
                    top,
                    radius,
                    (0.0f64).to_radians(),
                    (90.0f64).to_radians(),
                );
                c.arc(
                    left,
                    top,
                    radius,
                    (90.0f64).to_radians(),
                    (180.0f64).to_radians(),
                );
                c.arc(
                    left,
                    bot,
                    radius,
                    (180.0f64).to_radians(),
                    (270.0f64).to_radians(),
                );
                c.close_path();
                c.fill().unwrap();
            }
            c.set_source_rgb(1.0, 1.0, 1.0);
            if let Some(text) = countdown.filter(|_| button.clock) {
                let ext = c.text_extents(text).unwrap();
                c.set_source_rgb(0.25, 0.87, 1.0);
                c.move_to(
                    left_edge + (button_width - ext.width()) / 2.0 - ext.x_bearing(),
                    (height as f64 - ext.height()) / 2.0 - ext.y_bearing() + pixel_shift_y,
                );
                c.show_text(text).unwrap();
            } else {
                button.render(&c, height, left_edge, button_width.ceil() as u64, pixel_shift_y);
            }
            if let Some(cpu) = button.graph {
                neon_music::graph_header(&c, cpu, left_edge, pixel_shift_y,
                                         button_width, f64::from(height), temperature);
            }
            let alpha = panel.flash_alpha(layer, i, now);
            if alpha > 0.0 {
                c.set_source_rgba(0.04, 0.71, 1.0, alpha);
                c.rectangle(left_edge + 2.0, 2.0, (button_width - 4.0).max(0.0), height as f64 - 4.0);
                c.fill().unwrap();
            }

            button.changed = false;

            if !complete_redraw {
                modified_regions.push(ClipRect::new(
                    height as u16 - top as u16 - radius as u16,
                    left_edge as u16,
                    height as u16 - bot as u16 + radius as u16,
                    left_edge as u16 + button_width as u16,
                ));
            }
        }

        panel.draw(&c, width as f64, height as f64, now);
        modified_regions
    }

    fn hit(&self, width: u16, height: u16, x: f64, y: f64, i: Option<usize>) -> Option<usize> {
        let virtual_button_width =
            (width as i32 - (BUTTON_SPACING_PX * (self.virtual_button_count - 1) as i32)) as f64
                / self.virtual_button_count as f64;

        let i = i.unwrap_or_else(|| {
            let virtual_i = (x / (width as f64 / self.virtual_button_count as f64)) as usize;
            self.buttons
                .iter()
                .position(|(start, _)| *start > virtual_i)
                .unwrap_or(self.buttons.len())
                - 1
        });
        if i >= self.buttons.len() {
            return None;
        }

        let start = self.buttons[i].0;
        let end = if i + 1 < self.buttons.len() {
            self.buttons[i + 1].0
        } else {
            self.virtual_button_count
        };

        let left_edge = (start as f64 * (virtual_button_width + BUTTON_SPACING_PX as f64)).floor();

        let button_width = virtual_button_width
            + ((end - start - 1) as f64 * (virtual_button_width + BUTTON_SPACING_PX as f64))
                .floor();

        if x < left_edge
            || x > (left_edge + button_width)
            || y < 0.1 * height as f64
            || y > 0.9 * height as f64
        {
            return None;
        }

        Some(i)
    }
}

struct Interface;

impl LibinputInterface for Interface {
    fn open_restricted(&mut self, path: &Path, flags: i32) -> Result<OwnedFd, i32> {
        let mode = flags & O_ACCMODE;

        OpenOptions::new()
            .custom_flags(flags)
            .read(mode == O_RDONLY || mode == O_RDWR)
            .write(mode == O_WRONLY || mode == O_RDWR)
            .open(path)
            .map(|file| file.into())
            .map_err(|err| err.raw_os_error().unwrap())
    }
    fn close_restricted(&mut self, fd: OwnedFd) {
        _ = File::from(fd);
    }
}

fn emit<F>(uinput: &mut UInputHandle<F>, ty: EventKind, code: u16, value: i32)
where
    F: AsRawFd,
{
    uinput
        .write(&[input_event {
            value,
            type_: ty as u16,
            code,
            time: timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
        }])
        .unwrap();
}

fn toggle_keys<F>(uinput: &mut UInputHandle<F>, codes: &Vec<Key>, value: i32)
where
    F: AsRawFd,
{
    if codes.is_empty() {
        return;
    }
    for kc in codes {
        emit(uinput, EventKind::Key, *kc as u16, value);
    }
    emit(
        uinput,
        EventKind::Synchronize,
        SynchronizeKind::Report as u16,
        0,
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--neon-controls-version") {
        println!("NEON_AUDIO_WIDE_1");
        return;
    }
    if args.get(1).map(String::as_str) == Some("--neon-version") {
        println!("NEON_CORE_V4_0 tiny-dfr 0.3.7");
        return;
    }
    if args.get(1).map(String::as_str) == Some("--neon-check-config") {
        let path = args.get(2).expect("config path required");
        if let Err(e) = config::validate_neon_file(path) {
            eprintln!("NEON config: {e}"); std::process::exit(1);
        }
        println!("NEON configuration valid");
        return;
    }
    let mut drm = DrmBackend::open_card().unwrap();
    real_main(&mut drm);
}

fn append_audio_button(layers: &mut [FunctionLayer]) {
    let layer = &mut layers[0];
    layer.buttons.push((layer.virtual_button_count, Button::new_text("AUDIO".to_owned(), Vec::new())));
    layer.virtual_button_count += 1;
}

fn real_main(drm: &mut DrmBackend) {
    let (height, width) = drm.mode().size();
    let (db_width, db_height) = drm.fb_info().unwrap().size();
    let mut uinput = UInputHandle::new(OpenOptions::new().write(true).open("/dev/uinput").unwrap());
    let mut backlight = BacklightManager::new();
    let mut cfg_mgr = ConfigManager::new();
    let (mut cfg, mut layers) = cfg_mgr.load_config(width);
    let mut pixel_shift = PixelShiftManager::new();

    let child = cfg.neon_fn_toggle.then(neon_controls::spawn_backend).flatten();
    let music_child = cfg.neon_fn_toggle.then(neon_music::spawn).flatten();
    // drop privileges to input and video group
    let groups = ["input", "video"];

    PrivDrop::default()
        .user("nobody")
        .group_list(&groups)
        .apply()
        .unwrap_or_else(|e| panic!("Failed to drop privileges: {}", e));

    let backend = child.map(neon_controls::Backend::new);
    let mut music = music_child.map(neon_music::Music::new);
    if music.is_some() {
        append_audio_button(&mut layers);
        layers.push(FunctionLayer::default());
    }
    let mut surface =
        ImageSurface::create(Format::ARgb32, db_width as i32, db_height as i32).unwrap();
    let mut active_layer = cfg.neon_requested_layer.min(layers.len() - 1);
    let mut applied_serial = cfg.neon_request_serial;
    let mut needs_complete_redraw = true;

    let mut input_tb = Libinput::new_with_udev(Interface);
    let mut input_main = Libinput::new_with_udev(Interface);
    input_tb.udev_assign_seat("seat-touchbar").unwrap();
    input_main.udev_assign_seat("seat0").unwrap();
    let udev_monitor = MonitorBuilder::new()
        .unwrap()
        .match_subsystem("power_supply")
        .unwrap()
        .listen()
        .unwrap();
    let epoll = Epoll::new(EpollCreateFlags::empty()).unwrap();
    epoll
        .add(input_main.as_fd(), EpollEvent::new(EpollFlags::EPOLLIN, 0))
        .unwrap();
    epoll
        .add(input_tb.as_fd(), EpollEvent::new(EpollFlags::EPOLLIN, 1))
        .unwrap();
    epoll
        .add(cfg_mgr.fd(), EpollEvent::new(EpollFlags::EPOLLIN, 2))
        .unwrap();
    epoll
        .add(&udev_monitor, EpollEvent::new(EpollFlags::EPOLLIN, 3))
        .unwrap();
    uinput.set_evbit(EventKind::Key).unwrap();
    // Application templates may introduce keys after a config refresh.
    if cfg.neon_fn_toggle {
        for key in [Key::LeftCtrl, Key::LeftShift, Key::LeftAlt, Key::Left, Key::Right, Key::Up, Key::A, Key::C, Key::F, Key::H, Key::L, Key::N, Key::R, Key::S, Key::T, Key::V, Key::W, Key::Y, Key::Z, Key::PreviousSong, Key::PlayPause, Key::NextSong, Key::VolumeDown, Key::VolumeUp, Key::F13, Key::F14, Key::F15, Key::F16, Key::F17, Key::F18, Key::F19, Key::F20, Key::F21, Key::F22, Key::F23, Key::F24] {
            uinput.set_keybit(key).unwrap();
        }
    }
    for layer in &layers {
        for button in &layer.buttons {
            for k in &button.1.action {
                uinput.set_keybit(*k).unwrap();
            }
        }
    }
    let mut dev_name_c = [0 as c_char; 80];
    let dev_name = "Dynamic Function Row Virtual Input Device".as_bytes();
    for i in 0..dev_name.len() {
        dev_name_c[i] = dev_name[i] as c_char;
    }
    uinput
        .dev_setup(&uinput_setup {
            id: input_id {
                bustype: 0x19,
                vendor: 0x1209,
                product: 0x316E,
                version: 1,
            },
            ff_effects_max: 0,
            name: dev_name_c,
        })
        .unwrap();
    uinput.dev_create().unwrap();

    let mut digitizer: Option<InputDevice> = None;
    let mut touches: HashMap<_, (usize, usize)> = HashMap::new();
    let mut panel = Panel::default();
    let mut overlay_slot = None;
    let mut shown_countdown = None;
    let mut temperature = None;
    let mut next_temperature = Instant::now();
    let mut was_idle = false;
    let mut idle_minute = None;
    let mut idle_playing = false;
    let mut next_audio_menu = Instant::now();
    let mut next_battery = Instant::now();
    let battery_device = find_battery_device();
    let mut idle_battery = None;
    let mut audio_until: Option<Instant> = None;
    let mut seek_slot = None;
    let mut last_redraw_ts = if layers[active_layer].faster_refresh {
        Local::now().second()
    } else {
        Local::now().minute()
    };
    loop {
        // Never rebuild a layer while its virtual keys are pressed.
        if cfg_mgr.update_config(&mut cfg, &mut layers, width, touches.is_empty() && overlay_slot.is_none()) {
            if music.is_some() {
                append_audio_button(&mut layers);
                layers.push(FunctionLayer::default());
            }
            active_layer = neon_mode::after_reload(active_layer, layers.len(),
                applied_serial, cfg.neon_request_serial, cfg.neon_requested_layer);
            applied_serial = cfg.neon_request_serial;
            needs_complete_redraw = true;
        }

        let now = Local::now();
        let ms_left = ((60 - now.second()) * 1000) as i32;
        let instant = Instant::now();
        let mut next_timeout_ms = min(min(ms_left, TIMEOUT_MS), panel.timeout_ms());
        let idle = backlight.idle_screen() && touches.is_empty()
            && overlay_slot.is_none() && seek_slot.is_none();
        let mut redraw_idle = idle && !was_idle;
        if idle {
            let minute = now.minute();
            redraw_idle |= idle_minute != Some(minute);
            idle_minute = Some(minute);
            if instant >= next_battery {
                let battery = battery_device.as_deref().map(|device| {
                    let (value, state) = get_battery_state(device);
                    (value, state == BatteryState::Charging)
                });
                redraw_idle |= battery != idle_battery;
                idle_battery = battery;
                next_battery = instant + Duration::from_secs(3);
            }
            next_timeout_ms = min(next_timeout_ms, 400);
        } else if was_idle {
            needs_complete_redraw = true;
        }
        was_idle = idle;
        if audio_until.is_some_and(|end| instant >= end) {
            audio_until = None;
            needs_complete_redraw = true;
        }
        if audio_until.is_some() {
            next_timeout_ms = min(next_timeout_ms, 200);
            if instant >= next_audio_menu {
                if let Some(music) = &music { music.command("audio"); }
                next_audio_menu = instant + Duration::from_secs(2);
            }
        }
        let music_visible = music.is_some() && active_layer + 1 == layers.len();
        let music_active = music_visible && !backlight.inactive();
        if let Some(music) = &mut music {
            music.show(music_active || idle, idle);
            let changed = music.refresh(instant);
            if idle {
                let playing = music.playing();
                redraw_idle |= idle_playing != playing || (playing && changed);
                idle_playing = playing;
                if playing {
                    next_timeout_ms = min(next_timeout_ms, 33);
                }
            } else {
                needs_complete_redraw |= changed;
                idle_playing = false;
            }
        }
        if music_active {
            next_timeout_ms = min(next_timeout_ms, 33);
        }
        if layers[active_layer].buttons.iter().any(|(_, button)| button.graph == Some(true)) {
            if instant >= next_temperature {
                let next = neon_music::cpu_temperature();
                needs_complete_redraw |= next != temperature;
                temperature = next;
                next_temperature = instant + Duration::from_secs(1);
            }
            next_timeout_ms = min(next_timeout_ms, 500);
        }
        if panel.tick(instant, overlay_slot.is_some(), backend.as_ref()) || panel.animating() {
            needs_complete_redraw = true;
        }
        let countdown = panel.countdown(instant);
        if countdown != shown_countdown {
            needs_complete_redraw = true;
            shown_countdown = countdown;
        }

        if cfg.enable_pixel_shift {
            let (pixel_shift_needs_redraw, pixel_shift_next_timeout_ms) = pixel_shift.update();
            if pixel_shift_needs_redraw {
                needs_complete_redraw = true;
            }
            next_timeout_ms = min(next_timeout_ms, pixel_shift_next_timeout_ms);
        }

        let current_ts = if layers[active_layer].faster_refresh {
            Local::now().second()
        } else {
            Local::now().minute()
        };
        if layers[active_layer].displays_time && (current_ts != last_redraw_ts) {
            needs_complete_redraw = true;
            last_redraw_ts = current_ts;
        }
        if layers[active_layer].displays_battery {
            for button in &mut layers[active_layer].buttons {
                if let ButtonImage::Battery(_, _, _) = button.1.image {
                    button.1.changed = true;
                }
            }
        }

        if redraw_idle || (!idle && (needs_complete_redraw
            || layers[active_layer].buttons.iter().any(|b| b.1.changed))) {
            let shift = if cfg.enable_pixel_shift {
                pixel_shift.get()
            } else {
                (0.0, 0.0)
            };
            let clips = if idle {
                neon_extra::idle(&surface, width, height, idle_battery, music.as_ref())
            } else if audio_until.is_some() {
                music.as_ref().unwrap().audio_menu(&surface, width, height)
            } else if music_visible {
                music.as_ref().unwrap().draw(&surface, width, height, instant)
            } else { layers[active_layer].draw(
                &cfg,
                width as i32,
                height as i32,
                &surface,
                shift,
                needs_complete_redraw || panel.overlay.is_some(),
                active_layer,
                &panel,
                shown_countdown.as_deref(),
                temperature,
                instant,
            ) };
            let data = surface.data().unwrap();
            drm.map().unwrap().as_mut()[..data.len()].copy_from_slice(&data);
            drm.dirty(&clips).unwrap();
            needs_complete_redraw = false;
        }

        match epoll.wait(
            &mut [EpollEvent::new(EpollFlags::EPOLLIN, 0)],
            next_timeout_ms as u16,
        ) {
            Err(Errno::EINTR) | Ok(_) => 0,
            e => e.unwrap(),
        };

        _ = udev_monitor.iter().last();

        input_tb.dispatch().unwrap();
        input_main.dispatch().unwrap();
        for event in &mut input_tb.clone().chain(input_main.clone()) {
            let was_inactive = backlight.inactive();
            backlight.process_event(&event);
            match event {
                Event::Device(DeviceEvent::Added(evt)) => {
                    let dev = evt.device();
                    if dev.name().contains(" Touch Bar") {
                        digitizer = Some(dev);
                    }
                }
                Event::Device(DeviceEvent::Removed(evt)) if digitizer.as_ref() == Some(&evt.device()) => {
                    for (_, (layer, btn)) in touches.drain() {
                        layers[layer].buttons[btn].1.set_active(&mut uinput, false);
                    }
                    digitizer = None;
                    overlay_slot = None;
                    seek_slot = None;
                    if let Some(music) = &mut music { music.finish_seek(false); }
                    panel.close();
                    needs_complete_redraw = true;
                }
                Event::Keyboard(KeyboardEvent::Key(key)) => {
                    if key.key() == Key::Fn as u32 {
                        if !touches.is_empty() || overlay_slot.is_some() || seek_slot.is_some() { continue; }
                        if was_inactive {
                            needs_complete_redraw = true;
                            continue;
                        }
                        if audio_until.take().is_some() {
                            needs_complete_redraw = true;
                            continue;
                        }
                        if panel.overlay.is_some() {
                            panel.close();
                            needs_complete_redraw = true;
                        }
                        let new_layer = neon_mode::on_fn(active_layer, layers.len(),
                            cfg.neon_fn_toggle, key.key_state() == KeyState::Pressed);
                        if active_layer != new_layer {
                            active_layer = new_layer;
                            needs_complete_redraw = true;
                        }
                    }
                }
                Event::Touch(te) => {
                    if Some(te.device()) != digitizer {
                        continue;
                    }
                    match te {
                        TouchEvent::Down(dn) => {
                            if was_inactive || backlight.current_bl() == 0 {
                                needs_complete_redraw = true;
                                continue;
                            }
                            let x = dn.x_transformed(width as u32);
                            let y = dn.y_transformed(height as u32);
                            if overlay_slot.is_some() || seek_slot.is_some() { continue; }
                            if audio_until.is_some() {
                                let relative = x / f64::from(width);
                                if relative < 0.10 {
                                    audio_until = None;
                                } else {
                                    let action = if relative < 0.46 { "audio-out" }
                                        else if relative < 0.82 { "audio-in" } else { "audio-mic" };
                                    if let Some(music) = &music { music.command(action); }
                                    audio_until = Some(Instant::now() + Duration::from_secs(12));
                                    next_audio_menu = Instant::now() + Duration::from_secs(2);
                                }
                                needs_complete_redraw = true;
                                continue;
                            }
                            match panel.overlay {
                                Some(Overlay::Slider { .. }) => {
                                    if let Some(backend) = &backend {
                                        panel.drag(x, f64::from(width), backend, Instant::now());
                                        overlay_slot = Some(dn.seat_slot());
                                        needs_complete_redraw = true;
                                    }
                                    continue;
                                }
                                Some(Overlay::Timer { .. }) => {
                                    panel.select(x, f64::from(width), Instant::now());
                                    needs_complete_redraw = true;
                                    continue;
                                }
                                None => {}
                            }
                            if music.is_some() && active_layer + 1 == layers.len() {
                                if let Some(music) = &mut music {
                                    if music.begin_seek(x, y, f64::from(width), f64::from(height)) {
                                        seek_slot = Some(dn.seat_slot());
                                        needs_complete_redraw = true;
                                    } else {
                                        needs_complete_redraw |= music.touch(x, f64::from(width), Instant::now());
                                    }
                                }
                                continue;
                            }
                            if let Some(btn) = layers[active_layer].hit(width, height, x, y, None) {
                                let button = &layers[active_layer].buttons[btn].1;
                                if cfg.neon_fn_toggle && active_layer == 0 && touches.is_empty() {
                                    let now = Instant::now();
                                    if let (Some(control), Some(backend)) = (button.control, &backend) {
                                        panel.open_slider(control, backend, now);
                                        overlay_slot = Some(dn.seat_slot());
                                        needs_complete_redraw = true;
                                        continue;
                                    }
                                    if music.is_some() && matches!(&button.image, ButtonImage::Text(text) if text == "AUDIO") {
                                        audio_until = Some(now + Duration::from_secs(12));
                                        if let Some(music) = &music { music.command("audio"); }
                                        next_audio_menu = now + Duration::from_secs(2);
                                        needs_complete_redraw = true;
                                        continue;
                                    }
                                    if button.clock {
                                        panel.overlay = Some(Overlay::Timer { expires: now + Duration::from_secs(8) });
                                        needs_complete_redraw = true;
                                        continue;
                                    }
                                }
                                touches.insert(dn.seat_slot(), (active_layer, btn));
                                layers[active_layer].buttons[btn]
                                    .1
                                    .set_active(&mut uinput, true);
                            }
                        }
                        TouchEvent::Motion(mtn) => {
                            if backlight.current_bl() == 0 { continue; }
                            if seek_slot == Some(mtn.seat_slot()) {
                                if let Some(music) = &mut music {
                                    music.move_seek(mtn.x_transformed(width as u32), f64::from(width));
                                    needs_complete_redraw = true;
                                }
                                continue;
                            }
                            if overlay_slot == Some(mtn.seat_slot()) {
                                if let Some(backend) = &backend {
                                    panel.drag(mtn.x_transformed(width as u32), f64::from(width), backend, Instant::now());
                                    needs_complete_redraw = true;
                                }
                                continue;
                            }
                            if !touches.contains_key(&mtn.seat_slot()) {
                                continue;
                            }

                            let x = mtn.x_transformed(width as u32);
                            let y = mtn.y_transformed(height as u32);
                            let (layer, btn) = *touches.get(&mtn.seat_slot()).unwrap();
                            let hit = layers[active_layer]
                                .hit(width, height, x, y, Some(btn))
                                .is_some();
                            layers[layer].buttons[btn].1.set_active(&mut uinput, hit);
                        }
                        TouchEvent::Up(up) => {
                            if seek_slot == Some(up.seat_slot()) {
                                seek_slot = None;
                                if let Some(music) = &mut music { music.finish_seek(true); }
                                needs_complete_redraw = true;
                                continue;
                            }
                            if overlay_slot == Some(up.seat_slot()) {
                                overlay_slot = None;
                                if let Some(Overlay::Slider { expires, .. }) = &mut panel.overlay {
                                    *expires = Instant::now() + Duration::from_secs(3);
                                }
                                continue;
                            }
                            if let Some((layer, btn)) = neon_mode::take_touch(&mut touches, &up.seat_slot()) {
                                let button = &mut layers[layer].buttons[btn].1;
                                if cfg.neon_fn_toggle && button.active {
                                    panel.flash = Some((layer, btn, Instant::now() + Duration::from_millis(220)));
                                }
                                button.set_active(&mut uinput, false);
                            }
                        }
                        TouchEvent::Cancel(cancel) => {
                            if seek_slot == Some(cancel.seat_slot()) {
                                seek_slot = None;
                                if let Some(music) = &mut music { music.finish_seek(false); }
                                needs_complete_redraw = true;
                            }
                            if overlay_slot == Some(cancel.seat_slot()) {
                                overlay_slot = None;
                                panel.close();
                                needs_complete_redraw = true;
                            }
                            if let Some((layer, btn)) = neon_mode::take_touch(&mut touches, &cancel.seat_slot()) {
                                layers[layer].buttons[btn].1.set_active(&mut uinput, false);
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        backlight.update_backlight(&cfg);
    }
}
