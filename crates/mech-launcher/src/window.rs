//! The launcher's window: one list that a mouse, a keyboard or a controller moves through.

use crate::browse::{Browser, Entry, Want};
use crate::decrypt::{self, Rpcs3};
use crate::fetch;
use crate::files::{Decrypted, Update, Version, check_decrypted, check_disc};
use crate::game_update;
use crate::look::{self, Art, DIM, GREEN, LIGHT, Look, ORANGE, RED, SIZE, Sight, YELLOW};
use crate::profiles::{self, Profile};
use crate::report::{self, KINDS};
use crate::settings::{BUTTONS, CHANNELS, FILTERS, LANGUAGES, RATES, SHADOWS, SIZES, Settings, TURNS, languages};
use crate::update::{self, New};
use crate::{output, pad, ps5, steam};
use anyhow::{Result, anyhow};
use eframe::egui::{self, Align2, Color32, Key, Pos2, Rect, Sense, TextureHandle, TextureOptions, Vec2, pos2, vec2};
use mech_runtime::FpsOverlay;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Item {
    /// Only there when there is a newer version.
    Update,
    Play,
    Setup,
    // Of the page to set up the game.
    Disc,
    Files,
    Patch,
    // Of the page about the decrypted files.
    Decrypt,
    Choose,
    // Of the page about the game's update.
    Download,
    Package,
    // Of the other pages with settings.
    Language,
    Rate,
    FpsOverlay,
    Size,
    Upscaling,
    Shadows,
    Filter,
    Screen,
    Volume,
    Gpu,
    Profile,
    Graphics,
    Options,
    Controls,
    Tools,
    Leave,
    // Of the page about controls.
    Mouse,
    Gyro,
    Buttons,
    Keys,
    // Of the page about profiles.
    Name,
    New,
    Export,
    Import,
    Remove,
    // Of the page with tools.
    Channel,
    Steam,
    Ps5,
    Report,
    Folder,
    // Of the page to report a problem.
    Kind,
    Saves,
    Make,
    Web,
    Back,
}

/// The number is [`fetch::MEGABYTES`].
const NO_RPCS3: &str = if cfg!(windows) {
    "No RPCS3 here. This gets it from its project's GitHub page (36 MB), decrypts the files, and removes it again."
} else {
    "No RPCS3 here. This gets it from its project's GitHub page (84 MB), decrypts the files, and removes it again."
};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Page {
    Main,
    Setup,
    Files,
    Patch,
    Profiles,
    Graphics,
    Options,
    Controls,
    Tools,
    Report,
}
impl Page {
    fn title(self) -> &'static str {
        match self {
            Page::Main => "Mechanized Recomp",
            Page::Setup => "Mechanized Recomp / Setup game",
            Page::Files => "Mechanized Recomp / Setup game / Decrypted files",
            Page::Patch => "Mechanized Recomp / Setup game / Game update",
            Page::Options => "Mechanized Recomp / Game options",
            Page::Profiles => "Mechanized Recomp / Profiles",
            Page::Graphics => "Mechanized Recomp / Graphics",
            Page::Controls => "Mechanized Recomp / Controls",
            Page::Tools => "Mechanized Recomp / Tools",
            Page::Report => "Mechanized Recomp / Report a problem",
        }
    }
    /// The rows, without Steam where there is none.
    fn items(self, steam: bool) -> Vec<Item> {
        let all: &[Item] = match self {
            Page::Main => &ITEMS,
            Page::Setup => &[Item::Disc, Item::Files, Item::Patch, Item::Back],
            Page::Files => &[Item::Decrypt, Item::Choose, Item::Back],
            Page::Patch => &[Item::Download, Item::Package, Item::Back],
            Page::Options => &[Item::Language, Item::Volume, Item::FpsOverlay, Item::Back],
            Page::Profiles => {
                &[Item::Profile, Item::Name, Item::New, Item::Export, Item::Import, Item::Remove, Item::Back]
            }
            Page::Graphics => &[
                Item::Rate,
                Item::Size,
                Item::Screen,
                Item::Upscaling,
                Item::Shadows,
                Item::Filter,
                Item::Gpu,
                Item::Back,
            ],
            Page::Controls => &[Item::Mouse, Item::Gyro, Item::Buttons, Item::Keys, Item::Back],
            Page::Tools => &[Item::Steam, Item::Ps5, Item::Report, Item::Folder, Item::Channel, Item::Back],
            Page::Report => &[Item::Kind, Item::Saves, Item::Make, Item::Web, Item::Back],
        };
        all.iter().copied().filter(|i| steam || *i != Item::Steam).collect()
    }
}
const ITEMS: [Item; 8] =
    [Item::Play, Item::Setup, Item::Profile, Item::Graphics, Item::Options, Item::Controls, Item::Tools, Item::Leave];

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
        let path = path.to_path_buf();
        Check::run(ctx, move || check(&path))
    }
    fn run(ctx: &egui::Context, work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Check<T> {
        let (to, coming) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            // Nobody listens any more when another path was chosen.
            let _ = to.send(work());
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

/// What came of something that took a while.
struct Done {
    say: String,
    /// The profile that was made.
    new: Option<Profile>,
    /// The folder with decrypted files that was made.
    files: Option<PathBuf>,
    /// The game's update is there now.
    patched: bool,
    /// A file to show to the user.
    show: Option<PathBuf>,
    /// This program was replaced.
    updated: bool,
}
impl Done {
    fn say(say: String) -> Done {
        Done { say, new: None, files: None, patched: false, show: None, updated: false }
    }
}

struct App {
    settings: Settings,
    data: PathBuf,
    page: Page,
    items: Vec<Item>,
    steam_here: bool,
    profiles: Vec<Profile>,
    /// The new name while it is typed.
    name: Option<String>,
    /// A profile is only taken away when that is asked twice.
    sure: bool,
    kind: usize,
    with_saves: bool,
    work: Check<Done>,
    /// How much of a long copy is done, in percent. 0 if nobody counts.
    percent: Arc<AtomicU32>,
    news: Option<String>,
    /// Open while the user looks for a file.
    browser: Option<Browser>,
    steam: InSteam,
    at: usize,
    disc: Check<(Version, Art)>,
    back: Option<TextureHandle>,
    logo: Option<TextureHandle>,
    files: Check<Decrypted>,
    /// The game's update, once the disc is known.
    patch: Check<Option<Update>>,
    /// The player's RPCS3, which can decrypt the files.
    rpcs3: Check<Rpcs3>,
    gpus: Vec<String>,
    /// A version that is newer than this one, once that is known.
    newer: Check<Option<New>>,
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

fn check_patch(ctx: &egui::Context, disc: &Path, data: &Path) -> Check<Option<Update>> {
    if disc.as_os_str().is_empty() {
        return Check { coming: None, result: None };
    }
    let (disc, data) = (disc.to_path_buf(), data.to_path_buf());
    Check::run(ctx, move || check_disc(&disc).map(|v| game_update::find(&disc, &data, v)))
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

/// Where each row begins, and how high it is.
fn places(items: &[Item]) -> Vec<(f32, f32)> {
    let mut y = 209.0;
    let small = if items.len() <= 8 { 36.0 } else { 32.0 };
    let place = |item: &Item| {
        let h = match item {
            Item::Play => 44.0,
            Item::Disc | Item::Files | Item::Patch => 52.0,
            _ => small,
        };
        let here = (y, h);
        // A little more room between the groups.
        y += h + if matches!(item, Item::Play | Item::Patch | Item::Gpu | Item::Remove | Item::Web | Item::Tools) {
            7.0
        } else {
            1.5
        };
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

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The end of a path tells more than its beginning.
fn short(p: &Path, most: usize) -> String {
    let s = p.to_string_lossy();
    let n = s.chars().count();
    if n <= most { s.into_owned() } else { format!("…{}", s.chars().skip(n + 1 - most).collect::<String>()) }
}

impl App {
    fn new(ctx: &egui::Context, mut settings: Settings, data: &Path, trouble: Option<String>) -> App {
        let profiles = profiles::list(data);
        if profiles.iter().all(|p| p.number != settings.profile) {
            settings.profile = profiles[0].number;
        }
        let steam_here = steam::possible();
        let mut gpus = vec![String::new()];
        gpus.extend(mech_video::cards().unwrap_or_default().into_iter().map(|c| c.name));
        gpus.dedup();
        App {
            disc: Check::start(ctx, &settings.disc, check_disc_with_art),
            files: Check::start(ctx, ps5::decrypted(&settings.disc, &settings.files), check_decrypted),
            patch: check_patch(ctx, &settings.disc, data),
            rpcs3: Check { coming: None, result: None },
            pad: listen(ctx.clone()),
            data: data.into(),
            page: Page::Main,
            items: Page::Main.items(steam_here),
            steam_here,
            profiles,
            name: None,
            sure: false,
            kind: 0,
            with_saves: false,
            work: Check { coming: None, result: None },
            percent: Arc::default(),
            news: None,
            browser: None,
            steam: if crate::own_program().is_ok_and(|p| steam::has(&p)) { InSteam::Yes } else { InSteam::No },
            at: 0,
            gpus,
            newer: Check { coming: None, result: None },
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
    fn checking(&self) -> bool {
        self.disc.coming.is_some() || self.files.coming.is_some() || self.patch.coming.is_some()
    }
    fn ready(&self) -> bool {
        self.disc.good() && self.files.good() && self.fits().is_ok() && self.patched().is_some()
    }

    /// Shows a page with the cursor on a row.
    fn open(&mut self, page: Page, on: Item) {
        self.page = page;
        self.items = page.items(self.steam_here);
        if page == Page::Main && self.new_version().is_some() {
            self.items.insert(0, Item::Update);
        }
        self.at = self.items.iter().position(|i| *i == on).unwrap_or(0);
    }
    /// Closes a page. False if there is only the first one.
    fn back(&mut self) -> bool {
        match self.page {
            Page::Main => return false,
            Page::Setup => self.open(Page::Main, Item::Setup),
            Page::Files => self.open(Page::Setup, Item::Files),
            Page::Patch => self.open(Page::Setup, Item::Patch),
            Page::Options => self.open(Page::Main, Item::Options),
            Page::Profiles => self.open(Page::Main, Item::Profile),
            Page::Graphics => self.open(Page::Main, Item::Graphics),
            Page::Controls => self.open(Page::Main, Item::Controls),
            Page::Tools => self.open(Page::Main, Item::Tools),
            Page::Report => self.open(Page::Tools, Item::Report),
        }
        true
    }

    fn new_version(&self) -> Option<&New> {
        self.newer.result.as_ref()?.as_ref().ok()?.as_ref()
    }
    /// Looks for a newer version in the channel that is chosen.
    fn look_for_updates(&mut self, ctx: &egui::Context) {
        let channel = self.settings.updates.clone();
        self.newer = Check { coming: None, result: None };
        if update::possible() && channel != "off" {
            self.newer = Check::run(ctx, move || update::look(&channel));
        }
    }
    fn follow_updates(&mut self) {
        let waited = self.newer.coming.is_some();
        self.newer.look();
        if waited && self.newer.coming.is_none() && self.page == Page::Main {
            // The cursor stays where the player has put it.
            self.open(Page::Main, self.items[self.at]);
        }
    }
    fn update(&mut self, ctx: &egui::Context) {
        let Some(new) = self.new_version().cloned() else { return };
        let percent = self.percent.clone();
        self.work(ctx, move || {
            let done = update::install(&new, &|part| percent.store((part * 100.0) as u32, Ordering::Relaxed));
            percent.store(0, Ordering::Relaxed);
            done.map(|()| Done { updated: true, ..Done::say(format!("Version {} is in place.", new.version)) })
        });
    }

    fn profile(&self) -> Profile {
        let mine = self.profiles.iter().find(|p| p.number == self.settings.profile);
        mine.unwrap_or(&self.profiles[0]).clone()
    }
    /// Something that takes a while, and writes files. One at a time.
    fn work(&mut self, ctx: &egui::Context, work: impl FnOnce() -> Result<Done, String> + Send + 'static) {
        if self.work.coming.is_none() {
            self.work = Check::run(ctx, work);
        }
    }
    fn export(&mut self, ctx: &egui::Context) {
        let (data, profile) = (self.data.clone(), self.profile());
        self.work(ctx, move || {
            let file = profiles::export(&data, &profile)?;
            let say = format!("Written to the folder \"shared\": {}", file_name(&file));
            Ok(Done { show: Some(file), ..Done::say(say) })
        });
    }
    fn import(&mut self, ctx: &egui::Context, zip: PathBuf) {
        let data = self.data.clone();
        self.work(ctx, move || {
            let new = profiles::import(&data, &zip)?;
            let say = format!("The saves are in a new profile: {}. It is chosen now.", new.name);
            Ok(Done { new: Some(new), ..Done::say(say) })
        });
    }
    fn report(&mut self, ctx: &egui::Context) {
        let (data, s, version) = (self.data.clone(), self.settings.clone(), self.version());
        let (kind, with_saves) = (self.kind, self.with_saves);
        self.work(ctx, move || {
            let file = report::make(&data, &s, version, kind, with_saves)?;
            let say =
                format!("Written to the folder \"shared\": {}. Look into it before you attach it.", file_name(&file));
            Ok(Done { show: Some(file), ..Done::say(say) })
        });
    }
    /// Makes the one file for the console.
    fn for_ps5(&mut self, ctx: &egui::Context) {
        if !self.disc.good() {
            self.trouble = Some("Choose your disc image first.".into());
            return;
        }
        let (s, data, percent) = (self.settings.clone(), self.data.clone(), self.percent.clone());
        self.work(ctx, move || {
            let file = ps5::make(&s.disc, &s.files, &data, &|part| {
                percent.store((part * 100.0) as u32, Ordering::Relaxed);
            });
            percent.store(0, Ordering::Relaxed);
            let file = file?;
            let say = format!("Copy this one file into the folder \"game\" on the PS5: {}", file_name(&file));
            Ok(Done { show: Some(file), ..Done::say(say) })
        });
    }
    /// Whether the game's update is there.
    fn patched(&self) -> Option<&Update> {
        self.patch.result.as_ref()?.as_ref().ok()?.as_ref()
    }
    /// Gets the game's update: the player's package, or Sony's.
    fn get_patch(&mut self, ctx: &egui::Context, own: Option<PathBuf>) {
        let Some(version) = self.version() else {
            self.trouble = Some("Choose your disc image first.".into());
            return;
        };
        let rpcs3 = self.rpcs3.result.clone().and_then(|r| r.ok()).or_else(|| decrypt::in_folder(&self.settings.files));
        let (data, percent) = (self.data.clone(), self.percent.clone());
        self.work(ctx, move || {
            let rpcs3 = rpcs3.or_else(decrypt::find);
            let made = game_update::make(own.as_deref(), rpcs3, version, &data, &|part| {
                percent.store((part * 100.0) as u32, Ordering::Relaxed);
            });
            percent.store(0, Ordering::Relaxed);
            let say = format!("The game's update {} is there.", made?.number);
            Ok(Done { patched: true, ..Done::say(say) })
        });
    }
    /// Looks for RPCS3 in the usual places, unless it is known.
    fn look_for_rpcs3(&mut self, ctx: &egui::Context) {
        if self.rpcs3.coming.is_none() && !self.rpcs3.good() {
            self.rpcs3 = Check::run(ctx, || decrypt::find().ok_or_else(|| "Download it".into()));
        }
    }
    /// Lets the player's RPCS3 decrypt what the game needs, or one that is downloaded for that.
    fn decrypt(&mut self, ctx: &egui::Context, rpcs3: Option<Rpcs3>) {
        if !self.disc.good() {
            self.trouble = Some("Choose your disc image first.".into());
            return;
        }
        let (disc, data, percent) = (self.settings.disc.clone(), self.data.clone(), self.percent.clone());
        self.work(ctx, move || {
            let made = match rpcs3 {
                Some(r) => decrypt::make(&r, &disc, &data),
                None => {
                    let made = fetch::make(&disc, &data, &|part| {
                        percent.store((part * 100.0) as u32, Ordering::Relaxed);
                    });
                    percent.store(0, Ordering::Relaxed);
                    made
                }
            }?;
            let say = "RPCS3 has decrypted the files.".into();
            Ok(Done { files: Some(made), ..Done::say(say) })
        });
    }
    fn follow_work(&mut self, ctx: &egui::Context) {
        self.rpcs3.look();
        self.work.look();
        match self.work.result.take() {
            Some(Ok(done)) => {
                self.news = Some(done.say);
                if done.updated {
                    self.newer.result = None;
                    // The new program reads them from the file.
                    let again = self.settings.save(&self.data).and_then(|()| update::restart());
                    match again {
                        Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                        Err(e) => self.trouble = Some(format!("The new version is in place. Start it again: {e}")),
                    }
                }
                if let Some(p) = done.files {
                    self.choose_files(ctx, p);
                    match self.patched() {
                        Some(_) => self.open(Page::Main, Item::Play),
                        None => self.open(Page::Setup, Item::Patch),
                    }
                }
                if done.patched {
                    self.open(Page::Main, Item::Play);
                    self.patch = check_patch(ctx, &self.settings.disc, &self.data);
                }
                if let Some(p) = done.new {
                    self.settings.profile = p.number;
                    self.profiles = profiles::list(&self.data);
                    self.open(Page::Profiles, Item::Profile);
                }
                // Windows of the desktop are of no use on a couch.
                if let Some(folder) = done.show.as_deref().and_then(Path::parent).filter(|_| !crate::couch()) {
                    let _ = report::open(folder.as_os_str());
                }
            }
            Some(Err(why)) => self.trouble = Some(why),
            None => {}
        }
    }
    fn new_profile(&mut self) {
        match profiles::create(&self.data) {
            Ok(p) => {
                self.settings.profile = p.number;
                self.news = Some(format!("{} is chosen now. It begins without saves.", p.name));
            }
            Err(why) => self.trouble = Some(why),
        }
        self.profiles = profiles::list(&self.data);
    }
    fn remove_profile(&mut self) {
        let profile = self.profile();
        if profile.number > 1 && !self.sure {
            self.sure = true;
            self.news = Some(format!("Press again to remove {}. Its saves are kept in a folder.", profile.name));
            return;
        }
        match profiles::remove(&self.data, profile.number) {
            Ok(to) => {
                self.news = Some(format!("Kept in the folder \"removed profiles\": {}", file_name(&to)));
                self.settings.profile = 1;
            }
            Err(why) => self.trouble = Some(why),
        }
        self.profiles = profiles::list(&self.data);
    }
    /// A name can be typed, or put together with a controller: up and down change the last letter, right adds one, and
    /// left takes one away.
    fn edit(&mut self, action: Action) {
        const LETTERS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_ ";
        let Some(name) = &mut self.name else { return };
        match action {
            Action::Move(by) => {
                let all: Vec<char> = LETTERS.chars().collect();
                let at = name.pop().and_then(|c| all.iter().position(|l| *l == c));
                let next = at.map_or(0, |at| (at as isize + by.signum()).rem_euclid(all.len() as isize) as usize);
                name.push(all[next]);
            }
            Action::Change(by) if by > 0 => {
                if name.chars().count() < profiles::LONGEST {
                    name.push(if name.is_empty() { 'A' } else { 'a' });
                }
            }
            Action::Change(_) => drop(name.pop()),
            Action::Page(_) => {}
            Action::Leave => self.name = None,
            Action::Use => {
                let name = self.name.take().unwrap_or_default();
                if !profiles::clean(&name).is_empty() {
                    if let Err(why) = profiles::rename(&self.data, self.settings.profile, &name) {
                        self.trouble = Some(why);
                    }
                    self.profiles = profiles::list(&self.data);
                }
            }
        }
    }
    /// Opens the form for a problem. Where there is no desktop, its address has to do.
    fn web(&mut self) {
        let page = report::page(&self.settings, self.version(), self.kind);
        if crate::couch() || report::open(page.as_ref()).is_err() {
            self.news = Some(format!("On a computer or a phone, go to {}", report::ISSUES));
        }
    }

    fn choose_disc(&mut self, ctx: &egui::Context, p: PathBuf) {
        self.disc = Check::start(ctx, &p, check_disc_with_art);
        self.files = Check::start(ctx, ps5::decrypted(&p, &self.settings.files), check_decrypted);
        self.patch = check_patch(ctx, &p, &self.data);
        self.settings.disc = p;
        (self.back, self.logo) = (None, None);
    }
    fn choose_files(&mut self, ctx: &egui::Context, p: PathBuf) {
        if let Some(rpcs3) = decrypt::in_folder(&p) {
            self.rpcs3 = Check { coming: None, result: Some(Ok(rpcs3.clone())) };
            return self.decrypt(ctx, Some(rpcs3));
        }
        self.files = Check::start(ctx, &p, check_decrypted);
        self.settings.files = p;
    }

    fn start(&mut self, now: f64) {
        let game = self.settings.save(&self.data).and_then(|()| crate::own_program()).and_then(|program| {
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
        let program = crate::own_program().map_err(|e| e.to_string());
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
            if crate::own_program().is_ok_and(|p| steam::has(&p)) {
                self.steam = InSteam::Yes;
            } else if now - since > 20.0 {
                self.steam = InSteam::Silent;
            }
        }
    }

    /// Dialogs of the system are for the mouse, and only where there are any.
    fn choose(&mut self, ctx: &egui::Context, want: Want, mouse: bool) {
        let shared = profiles::shared(&self.data);
        let now = match want {
            Want::Disc => &self.settings.disc,
            Want::Folder => &self.settings.files,
            Want::Saves | Want::Package => &shared,
        };
        if !mouse || crate::couch() {
            self.browser = Some(Browser::open(want, now));
            return;
        }
        let d = rfd::FileDialog::new();
        let chosen = match want {
            Want::Disc => d.set_title("Your disc image").add_filter("Disc image", &["iso", "ISO"]).pick_file(),
            Want::Folder => d.set_title("The folder with your decrypted files, or with RPCS3").pick_folder(),
            Want::Saves => d.set_title("A zip with saves").add_filter("Zip", &["zip", "ZIP"]).pick_file(),
            Want::Package => d.set_title("The game's update").add_filter("PS3 package", &["pkg", "PKG"]).pick_file(),
        };
        if let Some(p) = chosen {
            self.chosen(ctx, want, p);
        }
    }
    fn chosen(&mut self, ctx: &egui::Context, want: Want, p: PathBuf) {
        match want {
            Want::Disc => self.choose_disc(ctx, p),
            Want::Folder => self.choose_files(ctx, p),
            Want::Saves => self.import(ctx, p),
            Want::Package => self.get_patch(ctx, Some(p)),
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
        if self.name.is_some() {
            return self.edit(action);
        }
        let item = self.items[self.at];
        let (ready, checking, version) = (self.ready(), self.checking(), self.version());
        if (item, action) != (Item::Remove, Action::Use) {
            self.sure = false;
        }
        if self.work.coming.is_some() && matches!(item, Item::Play | Item::Remove | Item::Update) {
            return;
        }
        if action == Action::Leave && self.back() {
            return;
        }
        let s = &mut self.settings;
        let by = match action {
            Action::Move(by) => return self.at = self.at.saturating_add_signed(by).min(self.items.len() - 1),
            Action::Page(_) => return,
            Action::Leave => return ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Action::Change(by) => Some(by),
            Action::Use => None,
        };
        match (item, by) {
            (Item::Update, None) => self.update(ctx),
            (Item::Channel, by) => {
                s.updates = step(&CHANNELS.map(|c| c.0.to_string()), &s.updates, by.unwrap_or(1));
                self.look_for_updates(ctx);
            }
            (Item::Play, None) if ready => self.start(ctx.input(|i| i.time)),
            (Item::Play, None) if !checking => {
                let files = self.files.good() && self.fits().is_ok();
                let first = [(self.disc.good(), Item::Disc), (files, Item::Files), (false, Item::Patch)];
                self.open(Page::Setup, first.into_iter().find(|f| !f.0).map_or(Item::Disc, |f| f.1));
            }
            (Item::Setup, None) => self.open(Page::Setup, Item::Disc),
            (Item::Patch, None) => self.open(Page::Patch, Item::Download),
            (Item::Download, None) => self.get_patch(ctx, None),
            (Item::Package, None) => self.choose(ctx, Want::Package, mouse),
            (Item::Options, None) => self.open(Page::Options, Item::Language),
            (Item::Disc, None) => self.choose(ctx, Want::Disc, mouse),
            (Item::Files, None) => {
                self.open(Page::Files, Item::Decrypt);
                self.look_for_rpcs3(ctx);
            }
            (Item::Decrypt, None) => match &self.rpcs3.result {
                Some(Ok(r)) => self.decrypt(ctx, Some(r.clone())),
                Some(Err(_)) => self.decrypt(ctx, None),
                None => {}
            },
            (Item::Choose, None) => self.choose(ctx, Want::Folder, mouse),
            (Item::Steam, None) if matches!(self.steam, InSteam::No | InSteam::Silent) => {
                self.add_to_steam(ctx.input(|i| i.time));
            }
            (Item::Language, by) => {
                let all = LANGUAGES.map(|l| l.0.to_string());
                s.language = step(&all[..languages(version)], &s.language, by.unwrap_or(1));
            }
            (Item::Rate, by) => s.rate = step(&RATES, &s.rate, by.unwrap_or(1)),
            (Item::FpsOverlay, by) => s.fps_overlay = step(&FpsOverlay::ALL, &s.fps_overlay, by.unwrap_or(1)),
            (Item::Size, by) => s.size = step(&SIZES, &s.size, by.unwrap_or(1)),
            (Item::Upscaling, _) => s.upscaling = !s.upscaling,
            (Item::Shadows, by) => s.shadows = step(&SHADOWS, &s.shadows, by.unwrap_or(1)),
            (Item::Filter, by) => s.filter = step(&FILTERS, &s.filter, by.unwrap_or(1)),
            (Item::Mouse, by) => s.mouse = step(&TURNS, &s.mouse, by.unwrap_or(1)),
            (Item::Gyro, by) => s.gyro = step(&TURNS, &s.gyro, by.unwrap_or(1)),
            (Item::Buttons, by) => {
                s.buttons = step(&BUTTONS.map(|b| b.0.to_string()), &s.buttons, by.unwrap_or(1));
            }
            (Item::Screen, _) => s.fullscreen = !s.fullscreen,
            (Item::Volume, Some(by)) => s.volume = s.volume.saturating_add_signed(by as i32 * 5).min(100),
            (Item::Gpu, by) => s.gpu = step(&self.gpus, &s.gpu, by.unwrap_or(1)),
            (Item::Folder, None) => {
                let done = std::fs::create_dir_all(&self.data).and_then(|()| report::open(self.data.as_os_str()));
                if let Err(e) = done {
                    self.trouble = Some(format!("{}: {e}", self.data.display()));
                }
            }
            (Item::Profile, None) if self.page == Page::Main => self.open(Page::Profiles, Item::Profile),
            (Item::Profile, by) => {
                let all: Vec<u32> = self.profiles.iter().map(|p| p.number).collect();
                s.profile = step(&all, &s.profile, by.unwrap_or(1));
            }
            (Item::Name, None) => self.name = Some(self.profile().name),
            (Item::New, None) => self.new_profile(),
            (Item::Export, None) => self.export(ctx),
            (Item::Import, None) => self.choose(ctx, Want::Saves, mouse),
            (Item::Remove, None) => self.remove_profile(),
            (Item::Graphics, None) => self.open(Page::Graphics, Item::Rate),
            (Item::Controls, None) => self.open(Page::Controls, Item::Mouse),
            (Item::Keys, None) => {
                let file = mech_runtime::keys_file(&self.data);
                if let Err(e) = file.and_then(|f| report::open(f.as_os_str())) {
                    self.trouble = Some(format!("keys.toml: {e}"));
                }
            }
            (Item::Tools, None) => self.open(Page::Tools, Item::Steam),
            (Item::Ps5, None) => self.for_ps5(ctx),
            (Item::Report, None) => self.open(Page::Report, Item::Kind),
            (Item::Kind, by) => {
                let all: Vec<usize> = (0..KINDS.len()).collect();
                self.kind = step(&all, &self.kind, by.unwrap_or(1));
            }
            (Item::Saves, _) => self.with_saves = !self.with_saves,
            (Item::Make, None) => self.report(ctx),
            (Item::Web, None) => self.web(),
            (Item::Back, None) => drop(self.back()),
            (Item::Leave, None) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
    }

    /// Name, value and explanation.
    fn describe(&self, item: Item) -> (&'static str, String, &'static str) {
        let s = &self.settings;
        match item {
            Item::Play => ("Sortie", String::new(), "Starts the game. In the game, hold Select + Start to leave it."),
            Item::Disc => (
                "Disc image",
                short(&s.disc, 38),
                "Your decrypted disc image (.iso), USA (BLUS31194) or Europe (BLES01898).",
            ),
            Item::Files => (
                "Decrypted files",
                short(&s.files, 38),
                "What the disc and the console keep encrypted. Your RPCS3 can make these files, or you choose a folder with them.",
            ),
            Item::Setup => (
                "Setup game",
                match (self.ready(), self.patched()) {
                    (true, Some(u)) => format!("Ready, version {}", u.number),
                    _ if self.checking() => "Checking…".into(),
                    _ => "Something is missing".into(),
                },
                "Your disc image, the decrypted files, and the game's update.",
            ),
            Item::Patch => (
                "Game update",
                String::new(),
                "The publisher's last update of the game: 1.02 in the USA, 1.01 in Europe. The game needs it.",
            ),
            Item::Download => (
                "Download it from Sony",
                self.busy(),
                "Gets it from the server that the console uses (37 MB). RPCS3 unpacks it, and is downloaded for that if you have none.",
            ),
            Item::Package => (
                "Choose your own file",
                self.busy(),
                "The update as a .pkg file, if you have kept one or the server is gone. You can also drop it on this window.",
            ),
            Item::Options => (
                "Game options",
                LANGUAGES.iter().find(|l| l.0 == s.language).map_or("", |l| l.1).into(),
                "Language, volume, and the FPS overlay.",
            ),
            Item::Decrypt => (
                "Make them with RPCS3",
                match &self.rpcs3.result {
                    _ if self.work.coming.is_some() => self.busy(),
                    Some(Ok(r)) => short(Path::new(&r.name()), 28),
                    Some(Err(why)) => why.clone(),
                    None => "Looking for it…".into(),
                },
                if self.rpcs3.good() || self.rpcs3.result.is_none() {
                    "Your RPCS3 decrypts what the game needs from your disc image. It needs no firmware for that."
                } else {
                    NO_RPCS3
                },
            ),
            Item::Choose => (
                "Choose a folder",
                String::new(),
                "The one with your RPCS3, or with EBOOT.elf, script.bhd.sdat.unedat and script.bdt.sdat.unedat.",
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
            Item::FpsOverlay => (
                "FPS overlay",
                match s.fps_overlay {
                    FpsOverlay::Off => "Off",
                    FpsOverlay::Simple => "Simple",
                    FpsOverlay::Detailed => "Detailed",
                }
                .into(),
                "Shows FPS and the slowest frame in the last second. F10 or Select + R3 changes it in game.",
            ),
            Item::Size => (
                "Resolution",
                size_name(s.size),
                "What the game is drawn with. More than your screen has makes edges smoother. Wide ones show more to the sides.",
            ),
            Item::Upscaling => (
                "Upscaling",
                if s.upscaling { "FSR 1" } else { "Plain" }.into(),
                "How a picture that is smaller than your screen is made larger. FSR 1 keeps edges sharp.",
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
            Item::Mouse => (
                "Mouse",
                if s.mouse == 0 { "Off".into() } else { format!("{} %", s.mouse) },
                "How far the mouse turns in missions. F8 frees the pointer. In menus the left button is Cross and the right one Circle.",
            ),
            Item::Gyro => (
                "Motion aiming",
                if s.gyro == 0 { "Off".into() } else { format!("{} %", s.gyro) },
                "How far the game turns when you tilt a controller with motion sensors. In Steam, set them to mouse instead.",
            ),
            Item::Buttons => (
                "Button pictures",
                BUTTONS.iter().find(|b| b.0 == s.buttons).map_or("Automatic", |b| b.1).into(),
                "Whose buttons the game shows. Automatic follows what you touched last.",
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
            Item::Profile => (
                "Profile",
                self.profile().name,
                "Each profile has its own saves and trophies. Enter shows more: a name, a new one, and saves as a zip.",
            ),
            Item::Graphics => (
                "Graphics",
                size_name(s.size),
                "Frame rate, resolution, full screen, shadows, textures, and the graphics card.",
            ),
            Item::Controls => ("Controls", String::new(), "Mouse, keys, and aiming by tilting the controller."),
            Item::Keys => (
                "Keys",
                String::new(),
                "Opens keys.toml, a text file that says which key or mouse button is which button of the controller.",
            ),
            Item::Update => (
                "Update",
                if self.work.coming.is_some() {
                    self.busy()
                } else {
                    self.new_version().map(|n| format!("Get version {}", n.version)).unwrap_or_default()
                },
                "Downloads the new version, puts it in the place of this one, and starts it. Saves and settings stay.",
            ),
            Item::Channel => (
                "Updates",
                CHANNELS.iter().find(|c| c.0 == s.updates).map_or("", |c| c.1).into(),
                "What the launcher offers. Beta has versions for testing too, which may have more bugs. Off does not ask GitHub.",
            ),
            Item::Tools => (
                "Tools",
                String::new(),
                "Add to Steam, prepare for a PS5, report a problem, updates, and the folder with saves and logs.",
            ),
            Item::Name => (
                "Name",
                self.name.as_ref().map_or_else(|| self.profile().name, |n| format!("{n}_")),
                "Type it, or with a controller: up and down change the last letter, right adds one, left takes one away.",
            ),
            Item::New => {
                ("New profile", String::new(), "Begins the game from the start. The other profiles stay as they are.")
            }
            Item::Export => (
                "Export saves",
                self.busy(),
                "Writes all saves of this profile into a zip, to keep or to give to others.",
            ),
            Item::Import => (
                "Import saves",
                self.busy(),
                "From a zip of another player, or from a report. They get a new profile. You can also drop the zip on this window.",
            ),
            Item::Remove => (
                "Remove profile",
                String::new(),
                "The saves are not deleted: they go to the folder \"removed profiles\".",
            ),
            Item::Ps5 => (
                "Prepare for PS5",
                self.busy(),
                "Makes one file with all that the PS5 version needs. It takes as much space as your disc image, which stays as it is.",
            ),
            Item::Report => (
                "Report a problem",
                String::new(),
                "Makes a zip with what is needed to find it. Nothing is sent by itself.",
            ),
            Item::Kind => ("Kind", KINDS[self.kind].0.into(), "What the problem is about."),
            Item::Saves => (
                "Saves",
                if self.with_saves { "In the zip" } else { "Not in the zip" }.into(),
                "Your progress, with the names of your pilot and team. It helps if it happens at one place in the game.",
            ),
            Item::Make => (
                "Make the zip",
                self.busy(),
                "Logs of the last three starts, settings and computer. Folders and names in them are replaced.",
            ),
            Item::Web => (
                "Open GitHub",
                String::new(),
                "The form for an issue, with version and computer filled in. Attach the zip there.",
            ),
            Item::Back => ("Back", String::new(), "To the page before."),
        }
    }

    fn busy(&self) -> String {
        match self.percent.load(Ordering::Relaxed) {
            _ if self.work.coming.is_none() => String::new(),
            0 => "Working…".into(),
            n => format!("{n} %"),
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
            Item::Patch => Some(match (&self.patch.result, self.patched()) {
                _ if self.patch.coming.is_some() => ("Checking…".into(), LIGHT),
                (_, Some(u)) => (format!("Version {} is there", u.number), GREEN),
                (Some(Ok(_)), None) => ("Not there yet".into(), YELLOW),
                _ => ("Choose your disc image first".into(), LIGHT),
            }),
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
        } else if item == Item::Setup {
            l.text(pos2(right, y), Align2::RIGHT_CENTER, &value, 15.0, if ready { GREEN } else { YELLOW });
        } else if matches!(item, Item::Graphics | Item::Options) {
            // Only shown here, and changed on their pages.
            l.text(pos2(right, y), Align2::RIGHT_CENTER, &value, 15.0, LIGHT);
        } else if item == Item::Steam {
            let color = if matches!(self.steam, InSteam::Yes | InSteam::Restart) { GREEN } else { YELLOW };
            l.text(pos2(right, y), Align2::RIGHT_CENTER, &value, 15.0, color);
        } else if matches!(
            item,
            Item::Name
                | Item::Export
                | Item::Import
                | Item::Make
                | Item::Decrypt
                | Item::Update
                | Item::Download
                | Item::Package
        ) {
            l.text(pos2(right, y), Align2::RIGHT_CENTER, &value, 15.0, if item == Item::Name { LIGHT } else { YELLOW });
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
        let state = if self.checking() {
            ("CHECKING", YELLOW)
        } else if !self.disc.good() {
            ("NO DISC", RED)
        } else if !self.files.good() {
            ("NO FILES", RED)
        } else if self.fits().is_err() {
            ("OTHER VERSION", RED)
        } else if !self.ready() {
            ("NO UPDATE", RED)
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
        self.patch.look();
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
        self.follow_work(&ctx);
        self.follow_updates();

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
            if let Some(name) = &mut self.name {
                // Letters go to the name. Keys that mean something else only do so without one.
                let typed =
                    i.events.iter().filter_map(|e| if let egui::Event::Text(t) = e { Some(&**t) } else { None });
                *name = typed.fold(std::mem::take(name), |all, t| all + t).chars().take(profiles::LONGEST).collect();
                actions.extend(i.key_pressed(Key::Backspace).then_some(Action::Change(-1)));
            }
            let typing = self.name.is_some();
            let meant = |k: Key| i.key_pressed(k) && !(typing && k == Key::Space);
            actions.extend(keys.iter().filter(|(k, _)| meant(*k)).map(|(_, a)| *a));
            (i.time, i.focused, i.raw.dropped_files.clone(), i.pointer.delta() != Vec2::ZERO)
        });
        for p in dropped.into_iter().map(|f| f.path().to_path_buf()) {
            if p.is_dir() {
                self.choose_files(&ctx, p);
            } else if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) {
                self.import(&ctx, p);
            } else if game_update::is_package(&p) {
                self.get_patch(&ctx, Some(p));
            } else {
                self.choose_disc(&ctx, p);
            }
        }

        let painter = ui.painter().clone();
        let l = Look::new(&painter, ui.max_rect());
        let unit = l.rect(0.0, 0.0, 1.0, 1.0).width();
        let rows_of = |items: &[Item]| -> Vec<Rect> {
            places(items).into_iter().map(|(y, h)| l.rect(MENU.0, y, MENU.1, h)).collect()
        };
        let rows = rows_of(&self.items);
        self.follow_steam(now);
        if self.browser.is_some() {
            clicks.extend(self.point(ui, &l));
        }
        for (n, r) in rows.iter().enumerate().filter(|_| self.browser.is_none()) {
            let hit = ui.interact(*r, ui.scope_id().with(n), Sense::click());
            // A pointer that rests somewhere does not hold a controller back.
            if hit.hovered() && moved && self.name.is_none() {
                self.at = n;
            }
            if hit.clicked() {
                // A click elsewhere is the end of typing.
                if self.name.is_some() {
                    clicks.push(Action::Use);
                    continue;
                }
                self.at = n;
                let arrow = arrows(*r, unit)[0];
                let before = |x: f32| hit.interact_pointer_pos().is_some_and(|p: Pos2| p.x < x);
                let back = before(arrow.right());
                let item = self.items[n];
                let choices = matches!(
                    item,
                    Item::Language
                        | Item::Rate
                        | Item::FpsOverlay
                        | Item::Size
                        | Item::Upscaling
                        | Item::Shadows
                        | Item::Filter
                        | Item::Mouse
                        | Item::Gyro
                        | Item::Buttons
                        | Item::Screen
                        | Item::Volume
                        | Item::Gpu
                        | Item::Profile
                        | Item::Kind
                        | Item::Saves
                        | Item::Channel
                );
                clicks.push(match (choices, back) {
                    // Its own page is behind the name of the row.
                    (true, true) if item == Item::Profile && self.page == Page::Main && before(arrow.left()) => {
                        Action::Use
                    }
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
                self.news = None;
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
        l.wide(l.at(60.0, 47.0), Align2::LEFT_CENTER, self.page.title(), 18.0, LIGHT);
        let version = format!("Version {}", env!("MECH_VERSION"));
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
        // What was just done may have opened another page.
        for (n, r) in rows_of(&self.items).iter().enumerate() {
            self.row(&l, *r, n);
        }

        // The bar with the buttons stays bright.
        if let Some(b) = &self.browser {
            files(&l, b);
        }
        l.fill(bar(664.0, 40.0), Color32::from_black_alpha(190));
        let (text, color) = match &self.trouble {
            Some(t) => (t.as_str(), RED),
            None if self.news.is_some() => (self.news.as_deref().unwrap_or_default(), GREEN),
            None => match &self.browser {
                Some(b) if b.want == Want::Saves => (self.describe(Item::Import).2, YELLOW),
                Some(b) if b.want == Want::Package => (self.describe(Item::Package).2, YELLOW),
                Some(b) if b.want == Want::Disc => ("Your decrypted disc image (.iso), USA or Europe.", YELLOW),
                Some(_) => ("The folder with your decrypted files, or the one with RPCS3.", YELLOW),
                None => (self.describe(self.items[self.at]).2, YELLOW),
            },
        };
        l.lines(l.at(60.0, 684.0), text, 14.0, color, 780.0);
        let keys = if self.browser.is_some() {
            "Enter / A: open    Left: up    Esc / B: cancel"
        } else if self.name.is_some() {
            "Enter / A: done    Esc / B: cancel"
        } else if self.page != Page::Main {
            "Enter / A: choose    Esc / B: back"
        } else {
            "Enter / A: choose    Esc / B: close"
        };
        l.text(l.at(1220.0, 684.0), Align2::RIGHT_CENTER, keys, 13.0, LIGHT);

        if let Some((_, since)) = &self.game {
            l.engaged(((now - since) / 0.25).clamp(0.0, 1.0) as f32, now);
        }
        // Nothing moves in the background.
        let busy = self.game.is_some() || self.work.coming.is_some() || matches!(self.steam, InSteam::Asked(_));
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
    let title = match b.want {
        Want::Disc => "DISC IMAGE",
        Want::Folder => "DECRYPTED FILES",
        Want::Saves => "ZIP WITH SAVES",
        Want::Package => "GAME UPDATE",
    };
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
        app.look_for_updates(&c.egui_ctx);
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
        app.items = Page::Main.items(false);
        let frame = |app: &mut App, events: Vec<egui::Event>| {
            let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, SIZE));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect, events, ..Default::default() }, |ui| app.draw(ui));
            // Nothing shows these pictures.
            out.textures_delta.clear();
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
        app.open(Page::Graphics, Item::Rate);
        middle(&mut app, 1200.0, Item::Rate);
        middle(&mut app, 1200.0, Item::Rate);
        middle(&mut app, 905.0, Item::Rate);
        middle(&mut app, 1200.0, Item::Size);
        middle(&mut app, 905.0, Item::Shadows);
        middle(&mut app, 1200.0, Item::Filter);
        middle(&mut app, 1200.0, Item::Upscaling);
        assert!(app.settings.upscaling);
        middle(&mut app, 1200.0, Item::Screen);
        app.open(Page::Options, Item::Language);
        middle(&mut app, 1200.0, Item::FpsOverlay);
        middle(&mut app, 905.0, Item::Volume);
        middle(&mut app, 1200.0, Item::Language);
        // Without files nothing starts, and the page for them opens.
        app.open(Page::Main, Item::Tools);
        click(&mut app, 800.0, 230.0);
        assert_eq!((app.page, app.items[app.at]), (Page::Setup, Item::Disc));
        assert_eq!((app.settings.rate, app.settings.fullscreen, app.settings.volume), (60, true, 95));
        assert_eq!((app.settings.size, app.settings.shadows, app.settings.filter), ([1280, 800], 50, 2));
        assert_eq!(app.settings.language, "french");
        assert_eq!(app.settings.fps_overlay, FpsOverlay::Simple);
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
        app.steam_here = true;
        app.open(Page::Setup, Item::Disc);
        let go = |app: &mut App, all: &[Action]| all.iter().for_each(|a| app.act(&ctx, *a, false));
        use Action::{Change, Leave, Move, Use};
        // Down to the disc, into the folder, past ".." to the file.
        go(&mut app, &[Use, Move(1), Use]);
        assert!(app.browser.is_some());
        go(&mut app, &[Move(1), Use]);
        assert!(app.browser.is_none());
        assert_eq!((app.items[app.at], &app.settings.disc), (Item::Disc, &top.join("disc/game.iso")));
        // The first line takes the folder that is shown; B changes nothing.
        go(&mut app, &[Move(1), Use, Move(1), Use, Action::Page(1), Change(1), Use]);
        assert_eq!(app.settings.files, top.join("disc"));
        go(&mut app, &[Use, Change(-1), Leave]);
        assert_eq!((app.browser.is_none(), &app.settings.files), (true, &top.join("disc")));
        go(&mut app, &[Leave]);
        assert_eq!((app.page, app.items[app.at]), (Page::Setup, Item::Files));
        // The update needs a disc.
        go(&mut app, &[Move(1), Use, Use]);
        assert_eq!((app.page, app.trouble.is_some()), (Page::Patch, true));
        go(&mut app, &[Leave, Leave]);
        assert_eq!((app.page, app.items[app.at]), (Page::Main, Item::Setup));
        go(&mut app, &[Move(3), Use, Change(1), Change(1), Leave, Move(-1), Use, Change(1)]);
        assert_eq!((&*app.settings.language, app.settings.rate), ("spanish", 60));
        go(&mut app, &[Move(1), Change(1), Move(2), Use, Leave]);
        assert_eq!((app.settings.size, app.settings.upscaling), ([1280, 800], true));
        assert_eq!((app.page, app.items[app.at]), (Page::Main, Item::Graphics));
        go(&mut app, &[Move(99)]);
        assert_eq!(app.items[app.at], Item::Leave);
        std::fs::remove_dir_all(&top).unwrap();
    }

    #[test]
    fn the_size_of_the_download_is_right() {
        assert!(NO_RPCS3.contains(&format!("({} MB)", fetch::MEGABYTES)));
    }

    #[test]
    fn every_page_is_drawn() {
        let ctx = egui::Context::default();
        ctx.set_fonts(look::fonts());
        let data = std::env::temp_dir().join(format!("mech-draw-{}", std::process::id()));
        let mut app = App::new(&ctx, Settings::default(), &data, None);
        let key = |app: &mut App, key: Key| {
            let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, SIZE));
            for pressed in [true, false] {
                let modifiers = Default::default();
                let events = vec![egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }];
                let mut out =
                    ctx.run_ui(egui::RawInput { screen_rect, events, ..Default::default() }, |ui| app.draw(ui));
                // Nothing shows these pictures.
                out.textures_delta.clear();
            }
        };
        // From a long page to a short one and back, by the keys that the user has.
        app.open(Page::Main, Item::Profile);
        key(&mut app, Key::Enter);
        assert_eq!(app.page, Page::Profiles);
        key(&mut app, Key::Escape);
        assert_eq!(app.page, Page::Main);
        app.open(Page::Main, Item::Tools);
        key(&mut app, Key::Enter);
        app.open(Page::Tools, Item::Report);
        key(&mut app, Key::Enter);
        assert_eq!(app.page, Page::Report);
        key(&mut app, Key::Escape);
        key(&mut app, Key::Escape);
        assert_eq!((app.page, app.items[app.at]), (Page::Main, Item::Tools));
    }

    #[test]
    fn profiles_with_a_controller() {
        use Action::{Change, Leave, Move, Use};
        let ctx = egui::Context::default();
        let data = std::env::temp_dir().join(format!("mech-pages-{}", std::process::id()));
        // What is chosen there is gone.
        let mut app = App::new(&ctx, Settings { profile: 7, ..Settings::default() }, &data, None);
        let go = |app: &mut App, all: &[Action]| all.iter().for_each(|a| app.act(&ctx, *a, false));
        assert_eq!(app.settings.profile, 1);
        app.open(Page::Main, Item::Profile);
        go(&mut app, &[Use, Move(2), Use]);
        assert_eq!((app.page, app.settings.profile, app.profiles.len()), (Page::Profiles, 2, 2));
        // Down to an empty name, then "B", and "b" one after the "a" that comes first.
        go(&mut app, &[Move(-1), Use]);
        go(&mut app, &[Change(-1); 20]);
        go(&mut app, &[Change(1), Move(1), Change(1), Move(1), Use]);
        assert_eq!(app.profile().name, "Bb");
        // Moving away in between takes the question back.
        go(&mut app, &[Move(4), Use, Move(-1), Move(1), Use]);
        assert_eq!(app.settings.profile, 2);
        go(&mut app, &[Use]);
        assert_eq!((app.settings.profile, app.profiles.len()), (1, 1));
        go(&mut app, &[Use, Use]);
        assert!(app.trouble.is_some());
        go(&mut app, &[Leave]);
        assert_eq!((app.page, app.items[app.at]), (Page::Main, Item::Profile));
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn all_rows_fit_into_the_menu() {
        for (steam, page) in [false, true].into_iter().flat_map(|s| {
            [
                Page::Main,
                Page::Setup,
                Page::Files,
                Page::Patch,
                Page::Profiles,
                Page::Graphics,
                Page::Options,
                Page::Controls,
                Page::Tools,
                Page::Report,
            ]
            .map(|p| (s, p))
        }) {
            let mut items = page.items(steam);
            if page == Page::Main {
                items.insert(0, Item::Update);
            }
            let all = places(&items);
            assert!(all.windows(2).all(|w| w[0].0 + w[0].1 < w[1].0));
            let (y, h) = all[all.len() - 1];
            assert!(y + h < 650.0, "{}", y + h);
        }
    }

    #[test]
    fn a_newer_version_gets_a_row() {
        let ctx = egui::Context::default();
        let data = std::env::temp_dir().join(format!("mech-newer-{}", std::process::id()));
        let mut app = App::new(&ctx, Settings::default(), &data, None);
        app.open(Page::Main, Item::Graphics);
        let (to, coming) = channel();
        app.newer.coming = Some(coming);
        app.follow_updates();
        assert_eq!(app.items[0], Item::Play);
        to.send(Ok(Some(New::default()))).unwrap();
        app.follow_updates();
        assert_eq!((app.items[0], app.items[app.at]), (Item::Update, Item::Graphics));
        app.open(Page::Tools, Item::Channel);
        app.act(&ctx, Action::Change(1), false);
        assert_eq!(app.settings.updates, "beta");
        // A program that is not from a release does not ask, so there is nothing newer now.
        app.act(&ctx, Action::Leave, false);
        assert_eq!((app.items[0], app.items[app.at]), (Item::Play, Item::Tools));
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
