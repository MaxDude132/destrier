//! What phone apps (`dst bundle --target android|ios`) share: the
//! orientations an app may be turned to, and the reasons it gives for the
//! phone's features it asks the person to allow.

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

/// Why the app asks for the phone's features that need the person's leave
/// (`location_reason`, `camera_reason` and `microphone_reason` in `[bundle]`): the sentence iOS
/// shows when it asks. A feature without a reason is not declared (no
/// Android permission; on iOS no usage key, or for the camera one saying it is
/// not used), and asking for it is refused.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reasons {
    /// `position`: the location while the app is in use.
    pub location: Option<String>,
    /// `take_photo`: the camera.
    pub camera: Option<String>,
    /// `record`: the microphone.
    pub microphone: Option<String>,
}
