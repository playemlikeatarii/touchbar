use cairo::{Context, Surface};
use drm::control::ClipRect;
use crate::neon_music::Music;

fn canvas(surface: &Surface, width: u16, height: u16) -> (Context, f64, f64) {
    let c = Context::new(surface).unwrap();
    let (w, h) = (f64::from(width), f64::from(height));
    c.translate(h, 0.0);
    c.rotate(std::f64::consts::FRAC_PI_2);
    c.set_source_rgb(0.012, 0.019, 0.031);
    c.paint().unwrap();
    c.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
    (c, w, h)
}

pub fn centered(c: &Context, text: &str, x: f64, y: f64, size: f64) {
    c.set_font_size(size);
    let ext = c.text_extents(text).unwrap();
    c.move_to(x - ext.width() / 2.0 - ext.x_bearing(),
              y - ext.height() / 2.0 - ext.y_bearing());
    c.show_text(text).unwrap();
}

pub fn idle(surface: &Surface, width: u16, height: u16, battery: Option<(u32, bool)>,
            music: Option<&Music>) -> Vec<ClipRect> {
    let (c, w, h) = canvas(surface, width, height);
    let offset = 8.0 * f64::from(chrono::Timelike::minute(&chrono::Local::now()) % 3) - 8.0;
    let clock = chrono::Local::now().format("%H:%M").to_string();
    c.set_source_rgb(0.60, 0.93, 1.0);
    centered(&c, &clock, w * 0.19 + offset, h * 0.5, h * 0.69);
    if let Some(music) = music.filter(|music| music.playing()) {
        music.spectrum(&c, w * 0.36, h * 0.15, w * 0.30, h * 0.70);
    }
    let x = w * 0.77 - offset;
    c.set_source_rgb(0.51, 0.89, 0.74);
    c.set_line_width(2.0);
    c.rectangle(x, h * 0.34, h * 0.60, h * 0.32);
    c.stroke().unwrap();
    c.rectangle(x + h * 0.60, h * 0.43, h * 0.06, h * 0.14);
    c.fill().unwrap();
    let label = if let Some((value, charging)) = battery {
        let value = value.min(100);
        c.rectangle(x + 3.0, h * 0.34 + 3.0, (h * 0.60 - 6.0) * f64::from(value) / 100.0,
                    h * 0.32 - 6.0);
        c.fill().unwrap();
        format!("{value}%{}", if charging { " +" } else { "" })
    } else {
        "—".to_owned()
    };
    centered(&c, &label, x + h * 2.05, h * 0.5, h * 0.59);
    vec![ClipRect::new(0, 0, height, width)]
}

