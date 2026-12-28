//! Builds without the feature `desktop` have no window system, controllers or sound of a desktop. What takes their place
//! belongs to the system that such a build is for. Until then it runs as with `MECH_HEADLESS`.

/// Never a window.
pub fn handles() -> Option<mech_video::Window> {
    None
}
pub fn headless() -> bool {
    true
}
pub fn run(_: String) -> ! {
    crate::stop("this build has no window")
}
