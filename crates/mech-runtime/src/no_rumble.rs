//! Builds without the feature `desktop` know no controller, so no motor either.

pub fn set(asked: [u8; 2]) {
    if asked != [0; 2] {
        crate::once!("the controller does not vibrate in this build");
    }
}
pub fn end() {}
