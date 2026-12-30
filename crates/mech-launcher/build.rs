//! Gives the Windows program its icon, as a resource file that the linker takes in.

use std::path::PathBuf;

#[path = "../mech-runtime/src/icon.rs"]
mod icon;

const ICON: u16 = 3;
const GROUP: u16 = 14;

fn resource(out: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(32u32.to_le_bytes());
    for n in [0xffff, kind, 0xffff, id] {
        out.extend(n.to_le_bytes());
    }
    // Version of the data, flags, language, version, characteristics.
    out.extend([0; 16]);
    out.extend(data);
    out.resize(out.len().next_multiple_of(4), 0);
}

/// Rows from the bottom up, blue first, then a mask that opacity makes needless.
fn bitmap(side: u32) -> Vec<u8> {
    let mut out = Vec::new();
    for n in [40, side, side * 2, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
        out.extend(n.to_le_bytes());
    }
    for row in icon::picture(side).chunks_exact(side as usize * 4).rev() {
        out.extend(row.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], p[3]]));
    }
    out.resize(out.len() + (side.div_ceil(32) * 4 * side) as usize, 0);
    out
}
fn png(side: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut p = png::Encoder::new(&mut out, side, side);
    p.set_color(png::ColorType::Rgba);
    p.write_header().and_then(|mut w| w.write_image_data(&icon::picture(side))).expect("a picture in memory");
    out
}

/// Reports about problems name the commit. Without Git, like in an archive of the source, it is not known.
fn commit() {
    let git = |a: &[&str]| {
        let out = std::process::Command::new("git").args(a).output().ok().filter(|o| o.status.success())?;
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let name = git(&["rev-parse", "--short=10", "HEAD"]).unwrap_or_else(|| "unknown commit".into());
    let changed = git(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
    // A beta is told its number by the workflow that builds it.
    let version = std::env::var("MECH_VERSION").unwrap_or_else(|_| env!("CARGO_PKG_VERSION").into());
    // Only a program from a release knows which one of the project's files it is.
    if std::env::var_os("MECH_VERSION").is_some() {
        println!("cargo:rustc-env=MECH_RELEASE=1");
    }
    println!("cargo:rerun-if-env-changed=MECH_VERSION");
    println!("cargo:rustc-env=MECH_VERSION={version}");
    println!("cargo:rustc-env=MECH_COMMIT={name}{}", if changed { ", changed" } else { "" });
    // A new commit writes to the first, and `git add` or another branch to the second or third.
    for file in ["logs/HEAD", "index", "HEAD"] {
        if let Some(path) = git(&["rev-parse", "--path-format=absolute", "--git-path", file]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    commit();
    println!("cargo:rerun-if-changed=../mech-runtime/src/icon.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    let mut out = Vec::new();
    // Such files begin with an empty resource.
    out.extend([0, 32].map(u32::to_le_bytes).concat());
    out.extend([0xffff, 0, 0xffff, 0].map(u16::to_le_bytes).concat());
    out.extend([0; 16]);
    let sides = [16u32, 24, 32, 48, 64, 256];
    let mut list: Vec<u8> = [0u16, 1, sides.len() as u16].map(u16::to_le_bytes).concat();
    for (n, side) in sides.into_iter().enumerate() {
        let (id, data) = (n as u16 + 1, if side == 256 { png(side) } else { bitmap(side) });
        // 256 is written as 0.
        list.extend([side as u8, side as u8, 0, 0, 1, 0, 32, 0]);
        list.extend((data.len() as u32).to_le_bytes());
        list.extend(id.to_le_bytes());
        resource(&mut out, ICON, id, &data);
    }
    resource(&mut out, GROUP, 1, &list);
    let to = PathBuf::from(std::env::var_os("OUT_DIR").expect("set by cargo")).join("icon.res");
    std::fs::write(&to, out).expect("the output folder can be written");
    println!("cargo:rustc-link-arg-bins={}", to.display());
}
