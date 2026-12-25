//! The launcher's window: one list that a mouse, a keyboard or a controller moves through.

use crate::files::{Decrypted, check_decrypted, check_disc};
use crate::look::{self, Art, DIM, GREEN, LIGHT, Look, ORANGE, RED, SIZE, Sight, YELLOW};
use crate::output;
use crate::settings::{FILTERS, RATES, SHADOWS, SIZES, Settings};
use anyhow::{Result, anyhow};
use eframe::egui::{self, Align2, Color32, Key, Pos2, Rect, Sense, TextureHandle, TextureOptions, Vec2, pos2, vec2};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, channel};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Item {
    Play,
    Disc,
    Files,
    Rate,
    Size,
    Shadows,
    Filter,
    Screen,
    Volume,
    Gpu,
    Folder,
    Leave,
}
const ITEMS: [Item; 12] = [
    Item::Play,
    Item::Disc,
    Item::Files,
    Item::Size,
    Item::Rate,
    Item::Shadows,
    Item::Filter,
    Item::Screen,
    Item::Volume,
    Item::Gpu,
    Item::Folder,
    Item::Leave,
];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Action {
    Move(isize),
    Change(isize),
    Use,
    Leave,
}

/// A check that runs on a thread of its own, because it reads a lot.
struct Check<T> {
    coming: Option<Receiver<Result<T, String>>>,
    result: Option<Result<T, String>>,
}
impl<T: Send + 'static> Check<T> {
    fn start(ctx: &egui::Context, path: &Path, check: fn(&Path) -> Result<T, String>) -> Check<T> {
        if path.as_os_str().is_empty() {
            return Check { coming: None, result: None };
        }
        let (to, coming) = channel();
        let (ctx, path) = (ctx.clone(), path.to_path_buf());
        std::thread::spawn(move || {
            // Nobody listens any more when another path was chosen.
            let _ = to.send(check(&path));
            ctx.request_repaint();
        });
        Check { coming: Some(coming), result: None }
    }
    fn look(&mut self) {
        if let Some(r) = self.coming.as_ref().and_then(|c| c.try_recv().ok()) {
            (self.coming, self.result) = (None, Some(r));
        }
    }
    fn good(&self) -> bool {
        matches!(self.result, Some(Ok(_)))
    }
    /// What to say below the path.
    fn status(&self, none: &str) -> (String, Color32) {
        match &self.result {
            _ if self.coming.is_some() => ("Checking…".into(), LIGHT),
            Some(Ok(_)) => ("Ready".into(), GREEN),
            Some(Err(why)) => (why.clone(), RED),
            None => (none.into(), YELLOW),
        }
    }
}

struct App {
    settings: Settings,
    data: PathBuf,
    at: usize,
    disc: Check<Art>,
    back: Option<TextureHandle>,
    logo: Option<TextureHandle>,
    files: Check<Decrypted>,
    gpus: Vec<String>,
    trouble: Option<String>,
    pad: Receiver<Action>,
    /// The game while it starts, and since when.
    game: Option<(Child, f64)>,
    /// When the window was first drawn.
    begin: Option<f64>,
    /// The settings and the running game, for when the window is gone.
    out: Rc<RefCell<(Settings, Option<Child>)>>,
}

fn check_disc_with_art(p: &Path) -> Result<Art, String> {
    check_disc(p).map(|()| Art::load(p))
}

/// Tells what buttons of any controller mean here, as long as somebody listens.
fn listen(ctx: egui::Context) -> Receiver<Action> {
    use gilrs::{Axis, Button as B, EventType::*};
    let (to, from) = channel();
    std::thread::spawn(move || {
        let Ok(mut g) = gilrs::Gilrs::new() else { return };
        let mut pushed = false;
        loop {
            let action = match g.next_event_blocking(None).map(|e| e.event) {
                Some(ButtonPressed(b, _)) => match b {
                    B::DPadUp => Action::Move(-1),
                    B::DPadDown => Action::Move(1),
                    B::DPadLeft => Action::Change(-1),
                    B::DPadRight => Action::Change(1),
                    B::South | B::Start => Action::Use,
                    B::East => Action::Leave,
                    _ => continue,
                },
                // Once for each push of the stick.
                Some(AxisChanged(a @ (Axis::LeftStickX | Axis::LeftStickY), v, _)) => {
                    if v.abs() < 0.3 {
                        pushed = false;
                    }
                    if v.abs() < 0.7 || std::mem::replace(&mut pushed, true) {
                        continue;
                    }
                    let way = v.signum() as isize;
                    if a == Axis::LeftStickX { Action::Change(way) } else { Action::Move(-way) }
                }
                _ => continue,
            };
            if to.send(action).is_err() {
                return;
            }
            ctx.request_repaint();
        }
    });
    from
}

/// The next one of `all`, without going around.
fn step<T: PartialEq + Clone>(all: &[T], now: &T, by: isize) -> T {
    let n = all.iter().position(|v| v == now).unwrap_or(0);
    all[n.saturating_add_signed(by).min(all.len() - 1)].clone()
}

fn size_name([w, h]: [u32; 2]) -> String {
    let more = match (w * 100 / h, [w, h]) {
        (_, [1280, 720]) => ", as on the console",
        (_, [1280, 800]) => ", Steam Deck",
        (_, [3840, 2160]) => ", 4K",
        (230..=245, _) => ", 21:9",
        (350..=360, _) => ", 32:9",
        _ => "",
    };
    format!("{w}x{h}{more}")
}

/// The end of a path tells more than its beginning.
fn short(p: &Path, most: usize) -> String {
    let s = p.to_string_lossy();
    let n = s.chars().count();
    if n <= most { s.into_owned() } else { format!("…{}", s.chars().skip(n + 1 - most).collect::<String>()) }
}

impl App {
    fn new(ctx: &egui::Context, settings: Settings, data: &Path, trouble: Option<String>) -> App {
        let mut gpus = vec![String::new()];
        gpus.extend(mech_video::gpu_names().unwrap_or_default());
        gpus.dedup();
        App {
            disc: Check::start(ctx, &settings.disc, check_disc_with_art),
            files: Check::start(ctx, &settings.files, check_decrypted),
            pad: listen(ctx.clone()),
            data: data.into(),
            at: 0,
            gpus,
            trouble,
            back: None,
            logo: None,
            game: None,
            begin: None,
            out: Rc::new(RefCell::new((settings.clone(), None))),
            settings,
        }
    }

    fn choose_disc(&mut self, ctx: &egui::Context, p: PathBuf) {
        self.disc = Check::start(ctx, &p, check_disc_with_art);
        self.settings.disc = p;
        (self.back, self.logo) = (None, None);
    }
    fn choose_files(&mut self, ctx: &egui::Context, p: PathBuf) {
        self.files = Check::start(ctx, &p, check_decrypted);
        self.settings.files = p;
    }

    fn start(&mut self, now: f64) {
        let game = self.settings.save(&self.data).and_then(|()| std::env::current_exe()).and_then(|program| {
            // A process of its own: the window of the game needs an event loop, and a process gets only one kind of it.
            Command::new(program).arg("--play").arg(format!("--data={}", self.data.display())).spawn()
        });
        match game {
            Ok(g) => self.game = Some((g, now)),
            Err(e) => self.trouble = Some(format!("The game cannot be started: {e}")),
        }
    }

    /// Waits for the game to have its window, or to stop before.
    fn follow(&mut self, ctx: &egui::Context) {
        let Some((g, _)) = &mut self.game else { return };
        match g.try_wait() {
            Ok(None) if !output::drawing(&self.data, g.id()) => {}
            Ok(Some(end)) if !end.success() => {
                self.trouble = Some(format!("The game stopped. {}", output::reason(&self.data)));
                self.game = None;
            }
            _ => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
    }

    fn act(&mut self, ctx: &egui::Context, action: Action) {
        let s = &mut self.settings;
        let by = match action {
            Action::Move(by) => return self.at = self.at.saturating_add_signed(by).min(ITEMS.len() - 1),
            Action::Leave => return ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Action::Change(by) => Some(by),
            Action::Use => None,
        };
        match (ITEMS[self.at], by) {
            (Item::Play, None) if self.disc.good() && self.files.good() => self.start(ctx.input(|i| i.time)),
            (Item::Disc, None) => {
                let d = rfd::FileDialog::new().set_title("Your disc image").add_filter("Disc image", &["iso", "ISO"]);
                if let Some(p) = d.pick_file() {
                    self.choose_disc(ctx, p);
                }
            }
            (Item::Files, None) => {
                if let Some(p) = rfd::FileDialog::new().set_title("The folder with your decrypted files").pick_folder()
                {
                    self.choose_files(ctx, p);
                }
            }
            (Item::Rate, by) => s.rate = step(&RATES, &s.rate, by.unwrap_or(1)),
            (Item::Size, by) => s.size = step(&SIZES, &s.size, by.unwrap_or(1)),
            (Item::Shadows, by) => s.shadows = step(&SHADOWS, &s.shadows, by.unwrap_or(1)),
            (Item::Filter, by) => s.filter = step(&FILTERS, &s.filter, by.unwrap_or(1)),
            (Item::Screen, _) => s.fullscreen = !s.fullscreen,
            (Item::Volume, Some(by)) => s.volume = s.volume.saturating_add_signed(by as i32 * 5).min(100),
            (Item::Gpu, by) => s.gpu = step(&self.gpus, &s.gpu, by.unwrap_or(1)),
            (Item::Folder, None) => {
                let program = if cfg!(windows) { "explorer" } else { "xdg-open" };
                let done =
                    std::fs::create_dir_all(&self.data).and_then(|()| Command::new(program).arg(&self.data).spawn());
                if let Err(e) = done {
                    self.trouble = Some(format!("{}: {e}", self.data.display()));
                }
            }
            (Item::Leave, None) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
    }

    /// Name, value and explanation.
    fn describe(&self, item: Item) -> (&'static str, String, &'static str) {
        let s = &self.settings;
        match item {
            Item::Play => {
                ("Sortie", String::new(), "Starts the game. The first start installs 5.2 GB, as on the console.")
            }
            Item::Disc => {
                ("Disc image", short(&s.disc, 38), "Your decrypted disc image (.iso) of the USA version, BLUS31194.")
            }
            Item::Files => (
                "Decrypted files",
                short(&s.files, 38),
                "A folder with EBOOT.elf, libsre.prx, libspurs_jq.prx, script.bhd.sdat.unedat and script.bdt.sdat.unedat.",
            ),
            Item::Rate => (
                "Frame rate",
                if s.rate == 30 { "30, as on the console".into() } else { format!("up to {}", s.rate) },
                "The most pictures per second in missions. More than 30 is new and may still have faults.",
            ),
            Item::Size => (
                "Resolution",
                size_name(s.size),
                "What the game is drawn with. More than your screen has makes edges smoother. Wide ones show more to the sides.",
            ),
            Item::Shadows => (
                "Shadows",
                match s.shadows {
                    100 => "As on the console".into(),
                    n if n < 100 => format!("Softer, {n} %"),
                    n => format!("Sharper, {n} %"),
                },
                "Less is faster, more is sharper.",
            ),
            Item::Filter => (
                "Texture filter",
                if s.filter == 1 { "As on the console".into() } else { format!("{}x", s.filter) },
                "Keeps ground and walls sharp in the distance. It costs little.",
            ),
            Item::Screen => (
                "Window",
                if s.fullscreen { "Full screen" } else { "Window" }.into(),
                "F11 changes it in the game too.",
            ),
            Item::Volume => ("Volume", format!("{} %", s.volume), "How loud the game is."),
            Item::Gpu => (
                "Graphics card",
                if s.gpu.is_empty() { "Automatic".into() } else { s.gpu.clone() },
                "Which one draws the game. It needs Vulkan 1.3.",
            ),
            Item::Folder => ("Open data folder", String::new(), "Saves, settings and logs of the game."),
            Item::Leave => ("Close", String::new(), "Leaves the launcher."),
        }
    }

    fn row(&self, l: &Look, r: Rect, n: usize) {
        let item = ITEMS[n];
        let (name, value, _) = self.describe(item);
        let here = n == self.at;
        let ready = self.disc.good() && self.files.good();
        let unit = l.rect(0.0, 0.0, 1.0, 1.0).width();
        let status = match item {
            Item::Disc => Some(self.disc.status("Not chosen yet")),
            Item::Files => Some(self.files.status("Not chosen yet")),
            _ => None,
        };
        let color = match (item, here) {
            (Item::Play, _) if !ready => DIM,
            (_, true) => Color32::WHITE,
            _ => ORANGE,
        };
        if here {
            l.fade(r, ORANGE.gamma_multiply(0.55), ORANGE.gamma_multiply(0.04));
            l.cursor(r.left_center() + vec2(14.0, 0.0) * unit, Color32::WHITE);
        }
        // The chosen one stands a little further to the right, as in the game.
        let left = r.left() + if here { 32.0 } else { 24.0 } * unit;
        let right = r.right() - 14.0 * unit;
        let y = if status.is_some() { r.top() + r.height() * 0.32 } else { r.center().y };
        let mark = if item == Item::Play { 14.0 } else { 9.0 };
        l.square(pos2(left, y), mark, if here { Color32::WHITE } else { color });
        let text = pos2(left + 14.0 * unit, y);
        if item == Item::Play {
            l.wide(text + vec2(4.0 * unit, 0.0), Align2::LEFT_CENTER, "SORTIE", 22.0, color);
            let say = if ready { "Start the game" } else { "Choose your files first" };
            l.text(pos2(right, y), Align2::RIGHT_CENTER, say, 15.0, if ready { LIGHT } else { YELLOW });
            return;
        }
        l.text(text, Align2::LEFT_CENTER, name, 17.0, color);
        if let Some((say, color)) = status {
            l.text(pos2(right, y), Align2::RIGHT_CENTER, &value, 13.0, LIGHT);
            l.lines(pos2(left + 14.0 * unit, r.top() + r.height() * 0.74), &say, 13.0, color, 470.0);
        } else if !value.is_empty() {
            // Between two arrows at fixed places, so that they stay below the pointer.
            let [a, b] = arrows(r, unit);
            let middle = pos2((a.center().x + b.center().x) / 2.0, y);
            l.text(middle, Align2::CENTER_CENTER, &value, 15.0, LIGHT);
            for (a, way) in [(a, -1.0), (b, 1.0)] {
                l.arrow(a.center(), way, if here { Color32::WHITE } else { ORANGE.gamma_multiply(0.7) });
            }
        }
    }

    fn sight(&self, closing: f32, now: f64) -> Sight {
        let s = &self.settings;
        let state = if self.disc.coming.is_some() || self.files.coming.is_some() {
            ("CHECKING", YELLOW)
        } else if !self.disc.good() {
            ("NO DISC", RED)
        } else if !self.files.good() {
            ("NO FILES", RED)
        } else {
            ("READY", GREEN)
        };
        Sight {
            closing,
            turn: (now * 0.12) as f32,
            levels: [s.rate as f32 / 120.0, s.volume as f32 / 100.0].map(|v| v.min(1.0)),
            values: [(format!("{:03}", s.rate), "FPS"), (format!("{:03}", s.volume), "VOLUME")],
            state,
        }
    }
}

/// Where the arrows of a row with choices are.
fn arrows(r: Rect, unit: f32) -> [Rect; 2] {
    let size = vec2(30.0 * unit, r.height());
    let at = |x: f32| Rect::from_min_size(pos2(r.right() - x * unit, r.top()), size);
    [at(330.0), at(34.0)]
}

/// Where the machine hangs in the picture of the disc.
const MACHINE: Vec2 = vec2(0.208, 0.51);
/// The menu's left edge and width.
const MENU: (f32, f32) = (690.0, 530.0);

impl App {
    fn draw(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.disc.look();
        self.files.look();
        if let Some(Ok(art)) = &mut self.disc.result {
            let load = |i: Option<egui::ColorImage>| i.map(|i| ctx.load_texture("disc", i, TextureOptions::LINEAR));
            if let Some(t) = load(art.back.take()) {
                self.back = Some(t);
            }
            if let Some(t) = load(art.logo.take()) {
                self.logo = Some(t);
            }
        }
        self.follow(&ctx);

        let mut actions: Vec<Action> = self.pad.try_iter().collect();
        let (now, focused, dropped, moved) = ctx.input(|i| {
            let keys = [
                (Key::ArrowUp, Action::Move(-1)),
                (Key::ArrowDown, Action::Move(1)),
                (Key::ArrowLeft, Action::Change(-1)),
                (Key::ArrowRight, Action::Change(1)),
                (Key::Enter, Action::Use),
                (Key::Space, Action::Use),
                (Key::Escape, Action::Leave),
            ];
            actions.extend(keys.iter().filter(|(k, _)| i.key_pressed(*k)).map(|(_, a)| *a));
            (i.time, i.focused, i.raw.dropped_files.clone(), i.pointer.delta() != Vec2::ZERO)
        });
        for p in dropped.into_iter().map(|f| f.path().to_path_buf()) {
            if p.is_dir() { self.choose_files(&ctx, p) } else { self.choose_disc(&ctx, p) }
        }

        let painter = ui.painter().clone();
        let l = Look::new(&painter, ui.max_rect());
        let unit = l.rect(0.0, 0.0, 1.0, 1.0).width();
        let mut y = 212.0;
        let mut rows = Vec::new();
        for item in ITEMS {
            let h = match item {
                Item::Play => 44.0,
                Item::Disc | Item::Files => 46.0,
                _ => 28.0,
            };
            rows.push(l.rect(MENU.0, y, MENU.1, h));
            // A little more room between the groups.
            y += h + if matches!(item, Item::Play | Item::Files | Item::Gpu) { 8.0 } else { 1.5 };
        }
        for (n, r) in rows.iter().enumerate() {
            let hit = ui.interact(*r, ui.scope_id().with(n), Sense::click());
            // A pointer that rests somewhere does not hold a controller back.
            if hit.hovered() && moved {
                self.at = n;
            }
            if hit.clicked() {
                self.at = n;
                let left = arrows(*r, unit)[0].right();
                let back = hit.interact_pointer_pos().is_some_and(|p: Pos2| p.x < left);
                let choices = !matches!(ITEMS[n], Item::Play | Item::Disc | Item::Files | Item::Folder | Item::Leave);
                actions.push(match (choices, back) {
                    (true, true) => Action::Change(-1),
                    (true, false) => Action::Change(1),
                    (false, _) => Action::Use,
                });
            }
        }
        for a in actions {
            // Once the game starts, buttons are not for the launcher any more.
            if self.game.is_none() {
                self.trouble = None;
                self.act(&ctx, a);
            }
        }

        let machine = l.back(self.back.as_ref(), MACHINE);
        let begin = *self.begin.get_or_insert(now);
        let closing = ((now - begin) / 0.9).clamp(0.0, 1.0) as f32;
        l.sight(machine, &self.sight(closing, now));

        // Bars over the whole width, as in the game's menus.
        let bar = |y: f32, h: f32| Rect::from_x_y_ranges(l.all.x_range(), l.at(0.0, y).y..=l.at(0.0, y + h).y);
        l.fill(bar(30.0, 34.0), Color32::from_black_alpha(170));
        l.wide(l.at(60.0, 47.0), Align2::LEFT_CENTER, "Mechanized Recomp", 18.0, LIGHT);
        let version = format!("Version {}", env!("CARGO_PKG_VERSION"));
        l.text(l.at(1220.0, 47.0), Align2::RIGHT_CENTER, &version, 13.0, DIM);

        let menu = l.rect(MENU.0 - 12.0, 80.0, MENU.1 + 24.0, 574.0);
        l.fill(menu, Color32::from_black_alpha(150));
        l.frame(menu, ORANGE);
        if let Some(logo) = &self.logo {
            let r = l.rect(MENU.0 + (MENU.1 - 218.0) / 2.0, 86.0, 218.0, 120.0);
            painter.image(logo.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        } else {
            l.wide(l.at(MENU.0 + MENU.1 / 2.0, 146.0), Align2::CENTER_CENTER, "NO SIGNAL", 26.0, DIM);
        }
        for (n, r) in rows.iter().enumerate() {
            self.row(&l, *r, n);
        }

        l.fill(bar(664.0, 40.0), Color32::from_black_alpha(190));
        let (text, color) = match &self.trouble {
            Some(t) => (t.as_str(), RED),
            None => (self.describe(ITEMS[self.at]).2, YELLOW),
        };
        l.lines(l.at(60.0, 684.0), text, 14.0, color, 800.0);
        l.text(l.at(1220.0, 684.0), Align2::RIGHT_CENTER, "Enter / A: choose    Esc / B: close", 13.0, LIGHT);

        if let Some((_, since)) = &self.game {
            l.engaged(((now - since) / 0.25).clamp(0.0, 1.0) as f32, now);
        }
        // Nothing moves in the background.
        if focused || self.game.is_some() || closing < 1.0 {
            ctx.request_repaint_after(std::time::Duration::from_millis(if closing < 1.0 { 0 } else { 33 }));
        }
        self.out.borrow_mut().0 = self.settings.clone();
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.draw(ui);
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.out.borrow_mut().1 = self.game.take().map(|g| g.0);
    }
}

fn icon() -> egui::IconData {
    const SIDE: u32 = 64;
    egui::IconData { rgba: mech_runtime::icon::picture(SIDE), width: SIDE, height: SIDE }
}

/// Returns the settings and the game, if the user started it. Whatever happens, the settings are saved when the window closes.
pub fn show(settings: Settings, data: &Path, trouble: Option<String>) -> Result<(Settings, Option<Child>)> {
    let viewport = egui::ViewportBuilder::default()
        .with_title("Mechanized Recomp")
        .with_inner_size(SIZE)
        .with_min_inner_size(SIZE * 0.5)
        .with_fullscreen(crate::big_picture())
        .with_icon(icon());
    let options = eframe::NativeOptions { viewport, renderer: eframe::Renderer::Glow, ..Default::default() };
    let out = Rc::new(RefCell::new((settings.clone(), None)));
    let to = out.clone();
    let create: eframe::AppCreator<'_> = Box::new(move |c| {
        c.egui_ctx.set_fonts(look::fonts());
        let mut app = App::new(&c.egui_ctx, settings, data, trouble);
        app.out = to;
        Ok(Box::new(app))
    });
    eframe::run_native("MechanizedRecomp", options, create).map_err(|e| anyhow!("no window: {e}"))?;
    let (settings, game) = out.replace((Settings::default(), None));
    if let Err(e) = settings.save(data) {
        eprintln!("note: the settings were not saved: {e}");
    }
    Ok((settings, game))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mouse_changes_settings() {
        let ctx = egui::Context::default();
        ctx.set_fonts(look::fonts());
        let mut app = App::new(&ctx, Settings::default(), Path::new("unused"), None);
        let frame = |app: &mut App, events: Vec<egui::Event>| {
            let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, SIZE));
            let _ = ctx.run_ui(egui::RawInput { screen_rect, events, ..Default::default() }, |ui| app.draw(ui));
        };
        let click = |app: &mut App, x: f32, y: f32| {
            let pos = pos2(x, y);
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            for e in [egui::Event::PointerMoved(pos), button(true), button(false)] {
                frame(app, vec![e]);
            }
            frame(app, vec![]);
        };
        let middle = |app: &mut App, x: f32, item: Item| {
            // The places of the rows, as they are drawn.
            let y = [234.0, 287.0, 334.5, 379.5, 409.0, 438.5, 468.0, 497.5, 527.0, 556.5, 592.5, 622.0]
                [ITEMS.iter().position(|i| *i == item).unwrap()];
            click(app, x, y);
            assert_eq!(ITEMS[app.at], item);
        };
        middle(&mut app, 1200.0, Item::Rate);
        middle(&mut app, 1200.0, Item::Rate);
        middle(&mut app, 905.0, Item::Rate);
        middle(&mut app, 1200.0, Item::Size);
        middle(&mut app, 905.0, Item::Shadows);
        middle(&mut app, 1200.0, Item::Filter);
        middle(&mut app, 1200.0, Item::Screen);
        middle(&mut app, 905.0, Item::Volume);
        // Without files nothing starts.
        middle(&mut app, 800.0, Item::Play);
        assert_eq!((app.settings.rate, app.settings.fullscreen, app.settings.volume), (60, true, 95));
        assert_eq!((app.settings.size, app.settings.shadows, app.settings.filter), ([1280, 800], 50, 2));
        assert!(app.game.is_none());
    }

    #[test]
    fn choices_end_at_both_ends() {
        assert_eq!(step(&RATES, &30, -1), 30);
        assert_eq!(step(&RATES, &60, 1), 90);
        assert_eq!(step(&RATES, &120, 1), 120);
        // A value from the file that is none of them.
        assert_eq!(step(&RATES, &75, 1), 60);
        assert_eq!([size_name([3440, 1440]), size_name([1920, 1080])], ["3440x1440, 21:9", "1920x1080"]);
        assert_eq!(short(Path::new("abcdefgh"), 5), "…efgh");
    }
}
