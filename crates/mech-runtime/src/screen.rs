//! How large and how finely the picture is drawn, as the user wants it. Without a choice it is the console's.

use mech_video::Quality;

/// Sizes a picture can have. More is of no use to any screen, and less cannot be read.
const LEAST: [u32; 2] = [480, 360];
const MOST: [u32; 2] = [7680, 4320];

/// "1920x1080" as numbers, if a picture can be of that size.
pub fn parse_size(text: &str) -> Option<[u32; 2]> {
    let (w, h) = text.trim().split_once(['x', 'X'])?;
    let size = [w.trim().parse().ok()?, h.trim().parse().ok()?];
    (0..2).all(|n| (LEAST[n]..=MOST[n]).contains(&size[n])).then_some(size)
}

/// What the options say, or the environment, which wins over them.
pub(crate) fn wanted() -> Quality {
    let o = crate::options();
    let (mut size, mut shadows, mut anisotropy) = (o.picture, o.shadows, o.anisotropy);
    let read = |name: &str, take: &mut dyn FnMut(&str) -> Option<()>| {
        if let Ok(text) = std::env::var(name)
            && take(&text).is_none()
        {
            eprintln!("note: {name}={text} makes no sense and is not used");
        }
    };
    read("MECH_SIZE", &mut |t| parse_size(t).map(|s| size = Some(s)));
    read("MECH_SHADOWS", &mut |t| t.parse().ok().map(|n| shadows = Some(n)));
    read("MECH_ANISOTROPY", &mut |t| t.parse().ok().map(|n| anisotropy = n));
    let console = Quality::default();
    Quality {
        picture: size.unwrap_or(console.picture),
        shadows: shadows.map_or(console.shadows, |n: u32| n.clamp(25, 400)),
        anisotropy: anisotropy.min(16),
    }
}

/// Before anything is drawn.
pub(crate) fn start() {
    mech_video::set_quality(wanted());
}

#[cfg(test)]
mod tests {
    use super::parse_size;

    #[test]
    fn only_sizes_that_a_screen_can_have() {
        assert_eq!(parse_size("1280x800"), Some([1280, 800]));
        assert_eq!(parse_size(" 5120 X 1440 "), Some([5120, 1440]));
        assert_eq!(parse_size("0x0"), None);
        assert_eq!(parse_size("99999x1080"), None);
        assert_eq!(parse_size("full"), None);
    }
}
