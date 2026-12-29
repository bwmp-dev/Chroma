use super::details::Details;

/// What leaving a page stops or discards.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Loss {
    Marks,
    Export,
    Upload,
    MarksAndUpload,
    Settings,
}

impl Loss {
    /// What would be lost, if anything. `leaves` tells whether the open clip's page is left, or only
    /// its editing.
    pub fn of(details: &Details, pending_settings: bool, leaves: bool) -> Option<Self> {
        match (details.is_sharing() && leaves, details.has_unsaved_marks()) {
            (false, false) => pending_settings.then_some(Self::Settings),
            (false, true) => Some(Self::Marks),
            (true, true) => Some(Self::MarksAndUpload),
            (true, false) if details.is_uploading() => Some(Self::Upload),
            (true, false) => Some(Self::Export),
        }
    }
}
