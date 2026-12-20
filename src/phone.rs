//! What phone apps (`dst bundle --target android|ios`) share: the
//! orientations an app may be turned to.

/// The orientations an app takes when the phone turns (`orientation` in
/// `[bundle]`, or `--orientation`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Orientation {
    /// Every one the phone allows.
    #[default]
    Any,
    /// Upright only.
    Portrait,
    /// On its side only, either way.
    Landscape,
}

impl Orientation {
    pub fn named(name: &str) -> Option<Orientation> {
        match name {
            "any" => Some(Orientation::Any),
            "portrait" => Some(Orientation::Portrait),
            "landscape" => Some(Orientation::Landscape),
            _ => None,
        }
    }
}
