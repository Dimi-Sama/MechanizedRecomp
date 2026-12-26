//! The launcher's window: one list that a mouse, a keyboard or a controller moves through.

use crate::browse::{Browser, Entry, Want};
use crate::files::{Decrypted, Version, check_decrypted, check_disc};
use crate::look::{self, Art, DIM, GREEN, LIGHT, Look, ORANGE, RED, SIZE, Sight, YELLOW};
use crate::settings::{FILTERS, LANGUAGES, RATES, SHADOWS, SIZES, Settings, languages};
use crate::{output, pad, steam};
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
    Language,
    Rate,
    Size,
    Shadows,
    Filter,
    Screen,
    Volume,
    Gpu,
    Folder,
    Steam,
    Leave,
}
const ITEMS: [Item; 14] = [
    Item::Play,
    Item::Disc,
    Item::Files,
    Item::Language,
    Item::Size,
    Item::Rate,
    Item::Shadows,
    Item::Filter,
    Item::Screen,
    Item::Volume,
    Item::Gpu,
    Item::Folder,
    Item::Steam,
    Item::Leave,
];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action {
    Move(isize),
    /// Many rows at once.
    Page(isize),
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

/// Whether the program is in the user's Steam library.
#[derive(Clone, Copy, PartialEq, Debug)]
enum InSteam {
    No,
    /// Steam was asked, and when.
    Asked(f64),
    /// It has not answered for a while.
    Silent,
    /// It is in Steam's list, which Steam reads when it starts.
    Restart,
    Yes,
}

struct App {
    settings: Settings,
    data: PathBuf,
    items: Vec<Item>,
    /// Open while the user looks for a file.
    browser: Option<Browser>,
    steam: InSteam,
    at: usize,
    disc: Check<(Version, Art)>,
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

fn check_disc_with_art(p: &Path) -> Result<(Version, Art), String> {
    check_disc(p).map(|v| (v, Art::load(p)))
}

/// What any controller asks for, as long as somebody listens.
fn listen(ctx: egui::Context) -> Receiver<Action> {
    let (to, from) = channel();
    std::thread::spawn(move || {
        pad::listen(|action| {
            let heard = to.send(action).is_ok();
            ctx.request_repaint();
            heard
        });
    });
    from
}

/// The rows of the menu: all, but without Steam where there is none.
fn items(steam: bool) -> Vec<Item> {
    ITEMS.into_iter().filter(|i| steam || *i != Item::Steam).collect()
}
/// Where each row begins, and how high it is.
fn places(items: &[Item]) -> Vec<(f32, f32)> {
    let mut y = 209.0;
    let small = if items.len() > 13 { 24.0 } else { 26.0 };
    let place = |item: &Item| {
        let h = match item {
            Item::Play => 44.0,
            Item::Disc | Item::Files => 46.0,
            _ => small,
        };
        let here = (y, h);
        // A little more room between the groups.
        y += h + if matches!(item, Item::Play | Item::Files | Item::Gpu) { 8.0 } else { 1.5 };
        here
    };
    items.iter().map(place).collect()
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
            items: items(steam::possible()),
            browser: None,
            steam: if std::env::current_exe().is_ok_and(|p| steam::has(&p)) { InSteam::Yes } else { InSteam::No },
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

    fn version(&self) -> Option<Version> {
        self.disc.result.as_ref()?.as_ref().ok().map(|d| d.0)
    }
    /// Whether the program among the files is the one of the disc, once both are known.
    fn fits(&self) -> Result<(), String> {
        match (&self.disc.result, &self.files.result) {
            (Some(Ok((version, _))), Some(Ok(files))) => files.executable(*version).map(|_| ()),
            _ => Ok(()),
        }
    }
    fn ready(&self) -> bool {
        self.disc.good() && self.files.good() && self.fits().is_ok()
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

    /// Asks Steam to take this program into its library.
    fn add_to_steam(&mut self, now: f64) {
        let program = std::env::current_exe().map_err(|e| e.to_string());
        let done = program.and_then(|program| {
            let usual = crate::data_folder(None).is_ok_and(|d| d == self.data);
            steam::add(&program, &self.data.join("steam"), (!usual).then_some(&*self.data))
        });
        match done {
            Ok(steam::Added::Asked) => self.steam = InSteam::Asked(now),
            Ok(steam::Added::AfterRestart) => self.steam = InSteam::Restart,
            Err(e) => self.trouble = Some(format!("Steam did not get the game: {e}")),
        }
    }
    /// Looks whether Steam did it. It writes its list a moment later.
    fn follow_steam(&mut self, now: f64) {
        if let InSteam::Asked(since) = self.steam {
            if std::env::current_exe().is_ok_and(|p| steam::has(&p)) {
                self.steam = InSteam::Yes;
            } else if now - since > 20.0 {
                self.steam = InSteam::Silent;
            }
        }
    }

    /// Dialogs of the system are for the mouse, and only where there are any.
    fn choose(&mut self, ctx: &egui::Context, want: Want, mouse: bool) {
        let now = if want == Want::Disc { &self.settings.disc } else { &self.settings.files };
        if !mouse || crate::couch() {
            self.browser = Some(Browser::open(want, now));
            return;
        }
        let d = rfd::FileDialog::new();
        let chosen = match want {
            Want::Disc => d.set_title("Your disc image").add_filter("Disc image", &["iso", "ISO"]).pick_file(),
            Want::Folder => d.set_title("The folder with your decrypted files").pick_folder(),
        };
        if let Some(p) = chosen {
            self.chosen(ctx, want, p);
        }
    }
    fn chosen(&mut self, ctx: &egui::Context, want: Want, p: PathBuf) {
        match want {
            Want::Disc => self.choose_disc(ctx, p),
            Want::Folder => self.choose_files(ctx, p),
        }
    }
    fn browse(&mut self, ctx: &egui::Context, action: Action) {
        let Some(b) = &mut self.browser else { return };
        match action {
            Action::Move(by) => b.step(by),
            Action::Page(by) => b.step(by * SHOWN as isize),
            Action::Change(by) if by < 0 => b.up(),
            Action::Change(_) => b.enter(),
            Action::Leave => self.browser = None,
            Action::Use => {
                let want = b.want;
                if let Some(p) = b.take() {
                    self.browser = None;
                    self.chosen(ctx, want, p);
                }
            }
        }
    }

    /// Waits for the game to have its window, or to stop before.
    fn follow(&mut self, ctx: &egui::Context) {
        let Some((g, _)) = &mut self.game else { return };
        match g.try_wait() {
            Ok(None) if !output::drawing(&self.data, g.id()) => {}
            Ok(Some(end)) if !end.success() => {
                self.trouble = Some(crate::stopped(end, &self.data));
                self.game = None;
            }
            _ => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
    }

    fn act(&mut self, ctx: &egui::Context, action: Action, mouse: bool) {
        if self.browser.is_some() {
            return self.browse(ctx, action);
        }
        let item = self.items[self.at];
        let (ready, version) = (self.ready(), self.version());
        let s = &mut self.settings;
        let by = match action {
            Action::Move(by) => return self.at = self.at.saturating_add_signed(by).min(self.items.len() - 1),
            Action::Page(_) => return,
            Action::Leave => return ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Action::Change(by) => Some(by),
            Action::Use => None,
        };
        match (item, by) {
            (Item::Play, None) if ready => self.start(ctx.input(|i| i.time)),
            (Item::Disc, None) => self.choose(ctx, Want::Disc, mouse),
            (Item::Files, None) => self.choose(ctx, Want::Folder, mouse),
            (Item::Steam, None) if matches!(self.steam, InSteam::No | InSteam::Silent) => {
                self.add_to_steam(ctx.input(|i| i.time));
            }
            (Item::Language, by) => {
                let all = LANGUAGES.map(|l| l.0.to_string());
                s.language = step(&all[..languages(version)], &s.language, by.unwrap_or(1));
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
            Item::Play => (
                "Sortie",
                String::new(),
                "Starts the game. The first start installs 5.2 GB. In the game, hold Select + Start to leave it.",
            ),
            Item::Disc => (
                "Disc image",
                short(&s.disc, 38),
                "Your decrypted disc image (.iso), USA (BLUS31194) or Europe (BLES01898).",
            ),
            Item::Files => (
                "Decrypted files",
                short(&s.files, 38),
                "A folder with EBOOT.elf, libsre.prx, libspurs_jq.prx, flashMP3.pic, script.bhd.sdat.unedat and script.bdt.sdat.unedat.",
            ),
            Item::Language => (
                "Language",
                LANGUAGES.iter().find(|l| l.0 == s.language).map_or("", |l| l.1).into(),
                match self.version() {
                    Some(Version::Usa) if s.language == "german" || s.language == "italian" => {
                        "Only the European disc has this language. This one shows English."
                    }
                    _ => "The texts of the game. A change counts from the next start.",
                },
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
            Item::Steam => (
                "Add to Steam",
                match self.steam {
                    InSteam::No => "",
                    InSteam::Asked(_) => "Asking Steam…",
                    InSteam::Silent => "No answer yet. Look in your library.",
                    InSteam::Restart => "Added. Now restart Steam.",
                    InSteam::Yes => "In your library",
                }
                .into(),
                "Puts the game into your Steam library: for Big Picture, and the gaming mode of a Steam Deck.",
            ),
            Item::Leave => ("Close", String::new(), "Leaves the launcher."),
        }
    }

    fn row(&self, l: &Look, r: Rect, n: usize) {
        let item = self.items[n];
        let (name, value, _) = self.describe(item);
        let here = n == self.at;
        let ready = self.ready();
        let unit = l.rect(0.0, 0.0, 1.0, 1.0).width();
        let status = match item {
            Item::Disc => Some(self.disc.status("Not chosen yet")),
            Item::Files => Some(self.fits().map_or_else(|why| (why, RED), |()| self.files.status("Not chosen yet"))),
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
        } else if item == Item::Steam {
            let color = if matches!(self.steam, InSteam::Yes | InSteam::Restart) { GREEN } else { YELLOW };
            l.text(pos2(right, y), Align2::RIGHT_CENTER, &value, 15.0, color);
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
        } else if !self.ready() {
            ("OTHER VERSION", RED)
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
/// How many files are shown at once, and how high each is.
const SHOWN: usize = 14;
const LINE: f32 = 31.0;
/// The menu's left edge and width.
const MENU: (f32, f32) = (690.0, 530.0);

impl App {
    fn draw(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.disc.look();
        self.files.look();
        if let Some(Ok((_, art))) = &mut self.disc.result {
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
        let mut clicks = Vec::new();
        let (now, focused, dropped, moved) = ctx.input(|i| {
            let keys = [
                (Key::ArrowUp, Action::Move(-1)),
                (Key::ArrowDown, Action::Move(1)),
                (Key::ArrowLeft, Action::Change(-1)),
                (Key::ArrowRight, Action::Change(1)),
                (Key::PageUp, Action::Page(-1)),
                (Key::PageDown, Action::Page(1)),
                (Key::Enter, Action::Use),
                (Key::Space, Action::Use),
                (Key::Escape, Action::Leave),
            ];
            // On a desktop, a controller may be playing something else right now.
            if !i.focused && !crate::couch() {
                actions.clear();
            }
            actions.extend(keys.iter().filter(|(k, _)| i.key_pressed(*k)).map(|(_, a)| *a));
            (i.time, i.focused, i.raw.dropped_files.clone(), i.pointer.delta() != Vec2::ZERO)
        });
        for p in dropped.into_iter().map(|f| f.path().to_path_buf()) {
            if p.is_dir() { self.choose_files(&ctx, p) } else { self.choose_disc(&ctx, p) }
        }

        let painter = ui.painter().clone();
        let l = Look::new(&painter, ui.max_rect());
        let unit = l.rect(0.0, 0.0, 1.0, 1.0).width();
        let rows: Vec<Rect> = places(&self.items).into_iter().map(|(y, h)| l.rect(MENU.0, y, MENU.1, h)).collect();
        self.follow_steam(now);
        if self.browser.is_some() {
            clicks.extend(self.point(ui, &l));
        }
        for (n, r) in rows.iter().enumerate().filter(|_| self.browser.is_none()) {
            let hit = ui.interact(*r, ui.scope_id().with(n), Sense::click());
            // A pointer that rests somewhere does not hold a controller back.
            if hit.hovered() && moved {
                self.at = n;
            }
            if hit.clicked() {
                self.at = n;
                let left = arrows(*r, unit)[0].right();
                let back = hit.interact_pointer_pos().is_some_and(|p: Pos2| p.x < left);
                let choices = !matches!(
                    self.items[n],
                    Item::Play | Item::Disc | Item::Files | Item::Folder | Item::Steam | Item::Leave
                );
                clicks.push(match (choices, back) {
                    (true, true) => Action::Change(-1),
                    (true, false) => Action::Change(1),
                    (false, _) => Action::Use,
                });
            }
        }
        let all = actions.into_iter().map(|a| (a, false)).chain(clicks.into_iter().map(|a| (a, true)));
        for (a, mouse) in all {
            // Once the game starts, buttons are not for the launcher any more.
            if self.game.is_none() {
                self.trouble = None;
                self.act(&ctx, a, mouse);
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

        // The bar with the buttons stays bright.
        if let Some(b) = &self.browser {
            files(&l, b);
        }
        l.fill(bar(664.0, 40.0), Color32::from_black_alpha(190));
        let (text, color) = match &self.trouble {
            Some(t) => (t.as_str(), RED),
            None => match &self.browser {
                Some(b) if b.want == Want::Disc => ("Your decrypted disc image (.iso), USA or Europe.", YELLOW),
                Some(_) => (self.describe(Item::Files).2, YELLOW),
                None => (self.describe(self.items[self.at]).2, YELLOW),
            },
        };
        l.lines(l.at(60.0, 684.0), text, 14.0, color, 780.0);
        let keys = if self.browser.is_some() {
            "Enter / A: open    Left: up    Esc / B: cancel"
        } else {
            "Enter / A: choose    Esc / B: close"
        };
        l.text(l.at(1220.0, 684.0), Align2::RIGHT_CENTER, keys, 13.0, LIGHT);

        if let Some((_, since)) = &self.game {
            l.engaged(((now - since) / 0.25).clamp(0.0, 1.0) as f32, now);
        }
        // Nothing moves in the background.
        let busy = self.game.is_some() || matches!(self.steam, InSteam::Asked(_));
        if focused || busy || closing < 1.0 {
            ctx.request_repaint_after(std::time::Duration::from_millis(if closing < 1.0 { 0 } else { 33 }));
        }
        self.out.borrow_mut().0 = self.settings.clone();
    }
}

/// The first of the files that are shown, so that the cursor is among them.
fn first(b: &Browser) -> usize {
    (b.at.saturating_sub(SHOWN / 2)).min(b.entries.len().saturating_sub(SHOWN))
}
fn line(l: &Look, n: usize) -> Rect {
    l.rect(256.0, 170.0 + n as f32 * LINE, 768.0, LINE - 2.0)
}
/// The list of files over the menu.
fn files(l: &Look, b: &Browser) {
    l.fill(l.all, Color32::from_black_alpha(120));
    let r = l.rect(240.0, 96.0, 800.0, 522.0);
    l.fill(r, Color32::from_rgb(0x10, 0x14, 0x16));
    l.frame(r, ORANGE);
    let title = if b.want == Want::Disc { "DISC IMAGE" } else { "DECRYPTED FILES" };
    l.wide(l.at(264.0, 122.0), Align2::LEFT_CENTER, title, 18.0, Color32::WHITE);
    let place = b.folder.as_ref().map_or("Where are they?".into(), |f| short(f, 80));
    l.text(l.at(264.0, 150.0), Align2::LEFT_CENTER, &place, 13.0, LIGHT);
    let from = first(b);
    for (n, e) in b.entries.iter().enumerate().skip(from).take(SHOWN) {
        let r = line(l, n - from);
        let here = n == b.at;
        if here {
            l.fade(r, ORANGE.gamma_multiply(0.55), ORANGE.gamma_multiply(0.04));
        }
        let color = match e {
            _ if here => Color32::WHITE,
            Entry::Here | Entry::File(_) => GREEN,
            _ => ORANGE,
        };
        let name = b.name(e);
        let name = if matches!(e, Entry::Folder(_)) && b.folder.is_some() { name + "/" } else { name };
        l.text(r.left_center() + (l.at(12.0, 0.0) - l.at(0.0, 0.0)), Align2::LEFT_CENTER, &name, 16.0, color);
    }
    if b.entries.len() > SHOWN {
        let count = format!("{} / {}", b.at + 1, b.entries.len());
        l.text(l.at(1016.0, 122.0), Align2::RIGHT_CENTER, &count, 13.0, DIM);
    }
}
impl App {
    /// The mouse in the list of files.
    fn point(&mut self, ui: &mut egui::Ui, l: &Look) -> Option<Action> {
        let b = self.browser.as_mut()?;
        let from = first(b);
        let wheel = |e: &egui::Event| if let egui::Event::MouseWheel { delta, .. } = e { delta.y } else { 0.0 };
        let turned: f32 = ui.ctx().input(|i| i.events.iter().map(wheel).sum());
        if turned != 0.0 {
            return Some(Action::Move(if turned > 0.0 { -1 } else { 1 }));
        }
        for n in from..b.entries.len().min(from + SHOWN) {
            let hit = ui.interact(line(l, n - from), ui.scope_id().with(("file", n)), Sense::click());
            // Only a click moves the cursor, because the list moves with it.
            if hit.clicked() {
                b.at = n;
                return Some(Action::Use);
            }
        }
        None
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
        .with_fullscreen(crate::couch())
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
        app.items = items(false);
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
            let row = app.items.iter().position(|i| *i == item).unwrap();
            let (top, h) = places(&app.items)[row];
            let y = top + h / 2.0;
            click(app, x, y);
            assert_eq!(app.items[app.at], item);
        };
        middle(&mut app, 1200.0, Item::Rate);
        middle(&mut app, 1200.0, Item::Rate);
        middle(&mut app, 905.0, Item::Rate);
        middle(&mut app, 1200.0, Item::Size);
        middle(&mut app, 905.0, Item::Shadows);
        middle(&mut app, 1200.0, Item::Filter);
        middle(&mut app, 1200.0, Item::Screen);
        middle(&mut app, 905.0, Item::Volume);
        middle(&mut app, 1200.0, Item::Language);
        // Without files nothing starts.
        middle(&mut app, 800.0, Item::Play);
        assert_eq!((app.settings.rate, app.settings.fullscreen, app.settings.volume), (60, true, 95));
        assert_eq!((app.settings.size, app.settings.shadows, app.settings.filter), ([1280, 800], 50, 2));
        assert_eq!(app.settings.language, "french");
        assert!(app.game.is_none());
    }

    #[test]
    fn everything_with_a_controller() {
        let ctx = egui::Context::default();
        let top = std::env::temp_dir().join(format!("mech-pad-{}", std::process::id()));
        std::fs::create_dir_all(top.join("disc")).unwrap();
        std::fs::write(top.join("disc/game.iso"), b"not one").unwrap();
        let settings = Settings { disc: top.join("gone.iso"), files: top.clone(), ..Settings::default() };
        let mut app = App::new(&ctx, settings, Path::new("unused"), None);
        app.items = items(true);
        let go = |app: &mut App, all: &[Action]| all.iter().for_each(|a| app.act(&ctx, *a, false));
        use Action::*;
        // Down to the disc, into the folder, past ".." to the file.
        go(&mut app, &[Move(1), Use, Move(1), Use]);
        assert!(app.browser.is_some());
        go(&mut app, &[Move(1), Use]);
        assert!(app.browser.is_none());
        assert_eq!((app.items[app.at], &app.settings.disc), (Item::Disc, &top.join("disc/game.iso")));
        // The first line takes the folder that is shown; B changes nothing.
        go(&mut app, &[Move(1), Use, Page(1), Change(1), Use]);
        assert_eq!(app.settings.files, top.join("disc"));
        go(&mut app, &[Use, Change(-1), Leave]);
        assert_eq!((app.browser.is_none(), &app.settings.files), (true, &top.join("disc")));
        go(&mut app, &[Move(1), Change(1), Change(1), Move(1), Change(1), Move(1), Change(1), Move(99)]);
        assert_eq!(app.settings.language, "spanish");
        assert_eq!((app.settings.size, app.settings.rate), ([1280, 800], 60));
        assert_eq!(app.items[app.at], Item::Leave);
        std::fs::remove_dir_all(&top).unwrap();
    }

    #[test]
    fn all_rows_fit_into_the_menu() {
        for steam in [false, true] {
            let all = places(&items(steam));
            assert!(all.windows(2).all(|w| w[0].0 + w[0].1 < w[1].0));
            let (y, h) = all[all.len() - 1];
            assert!(y + h < 650.0, "{}", y + h);
        }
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
