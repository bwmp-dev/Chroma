use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::browse::Group;
use crate::clips::Clip;

/// The clips chosen to be changed together. Apart from the one a window highlights, which is
/// `current` here.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Selection {
    paths: HashSet<PathBuf>,
    /// Where a range starts.
    anchor: Option<PathBuf>,
}

fn shown(groups: &[Group]) -> impl Iterator<Item = &Clip> {
    groups.iter().flat_map(|group| &group.clips)
}

impl Selection {
    pub fn len(&self) -> usize {
        self.paths.len()
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.paths.contains(path)
    }

    /// The selected clips in the order shown.
    pub fn clips(&self, groups: &[Group]) -> Vec<Clip> {
        if self.is_empty() {
            return Vec::new();
        }
        let clips = shown(groups).filter(|clip| self.contains(&clip.path));
        clips.cloned().collect()
    }

    /// The files to drag with a clip: all selected ones, if it is one of them.
    pub fn dragged(&self, path: &Path) -> Vec<PathBuf> {
        let mut paths = if self.contains(path) {
            self.paths.iter().cloned().collect()
        } else {
            vec![path.to_owned()]
        };
        paths.retain(|path| path.is_file());
        paths.sort();
        paths
    }

    /// Adds a clip, or removes it. The first one added also adds `current`, if there is one.
    pub fn toggle(&mut self, groups: &[Group], path: &Path, current: Option<&Path>) {
        let is_shown = |path: &&Path| shown(groups).any(|clip| clip.path == *path);
        if !is_shown(&path) {
            return;
        }
        if self.is_empty() {
            let current = current.filter(is_shown);
            self.paths.extend(current.map(Path::to_owned));
            self.paths.insert(path.into());
        } else if !self.paths.remove(path) {
            self.paths.insert(path.into());
        }
        self.anchor = Some(path.into());
    }

    /// Selects only the clips from where the last range started, or else from `current`, to
    /// `path`.
    pub fn extend(&mut self, groups: &[Group], path: &Path, current: Option<&Path>) {
        let anchor = self.anchor.as_deref().filter(|_| !self.is_empty());
        let position = |path: &Path| shown(groups).position(|clip| clip.path == path);
        let Some(end) = position(path) else {
            return;
        };
        let start = anchor.or(current).and_then(position).unwrap_or(end);
        let range = shown(groups)
            .skip(start.min(end))
            .take(start.abs_diff(end) + 1);
        self.paths = range.map(|clip| clip.path.clone()).collect();
        self.anchor = shown(groups).nth(start).map(|clip| clip.path.clone());
    }

    pub fn select_all(&mut self, groups: &[Group]) {
        self.paths = shown(groups).map(|clip| clip.path.clone()).collect();
        self.anchor = None;
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Drops the clips that aren't shown, so that nothing is ever done to a clip out of sight.
    pub fn retain_shown(&mut self, groups: &[Group]) {
        if self.is_empty() {
            return;
        }
        let shown: HashSet<_> = shown(groups).map(|clip| &clip.path).collect();
        self.paths.retain(|path| shown.contains(path));
        self.anchor.take_if(|path| !shown.contains(path));
    }

    pub fn rename(&mut self, old: &Path, new: &Path) {
        if self.paths.remove(old) {
            self.paths.insert(new.into());
        }
        if self.anchor.as_deref() == Some(old) {
            self.anchor = Some(new.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;

    /// Two days: a, b, c and then d, e.
    fn days() -> Vec<Group> {
        [("Today", &["a", "b", "c"][..]), ("Yesterday", &["d", "e"])]
            .map(|(label, names)| Group {
                label: label.into(),
                clips: names.iter().map(|name| clip(name)).collect(),
            })
            .into()
    }

    fn clip(name: &str) -> Clip {
        Clip {
            path: name.into(),
            name: name.into(),
            modified: SystemTime::UNIX_EPOCH,
            size: 0,
        }
    }

    fn selected(selection: &Selection, groups: &[Group]) -> String {
        let clips = selection.clips(groups);
        assert_eq!(clips.len(), selection.len(), "nothing hidden is selected");
        clips.into_iter().map(|clip| clip.name).collect()
    }

    #[test]
    fn toggling_starts_from_the_current_clip() {
        let (groups, path) = (days(), Path::new);
        let mut selection = Selection::default();
        for (toggled, current, expected) in [
            ("d", Some("b"), "bd"),
            ("a", Some("d"), "abd"),
            ("d", Some("a"), "ab"),
            ("a", None, "b"),
            ("b", None, ""),
            ("b", Some("b"), "b"),
            ("hidden", None, "b"),
            ("b", None, ""),
            ("a", Some("hidden"), "a"),
        ] {
            selection.toggle(&groups, path(toggled), current.map(path));
            assert_eq!(selected(&selection, &groups), expected);
        }
    }

    #[test]
    fn a_range_follows_the_order_shown_and_keeps_its_start() {
        let (groups, path) = (days(), Path::new);
        let mut selection = Selection::default();
        for (to, current, expected) in [
            ("d", Some("b"), "bcd"),
            ("e", Some("d"), "bcde"),
            ("a", Some("e"), "ab"),
            ("b", Some("a"), "b"),
        ] {
            selection.extend(&groups, path(to), current.map(path));
            assert_eq!(selected(&selection, &groups), expected);
        }
        selection.toggle(&groups, path("d"), None);
        selection.extend(&groups, path("e"), None);
        assert_eq!(selected(&selection, &groups), "de");

        selection.clear();
        selection.extend(&groups, path("c"), None);
        assert_eq!(selected(&selection, &groups), "c");
        selection.clear();
        selection.extend(&groups, path("c"), Some(path("hidden")));
        assert_eq!(selected(&selection, &groups), "c");
        selection.extend(&groups, path("hidden"), None);
        assert_eq!(selected(&selection, &groups), "c");
    }

    #[test]
    fn hidden_clips_never_stay_selected() {
        let mut groups = days();
        let mut selection = Selection::default();
        selection.select_all(&groups);
        assert_eq!(selected(&selection, &groups), "abcde");

        groups.remove(0);
        selection.retain_shown(&groups);
        assert_eq!(selected(&selection, &groups), "de");
        selection.retain_shown(&days());
        assert_eq!(selected(&selection, &days()), "de", "they don't come back");

        selection.toggle(&days(), Path::new("a"), None);
        selection.retain_shown(&groups);
        selection.extend(&days(), Path::new("e"), Some(Path::new("d")));
        assert_eq!(
            selected(&selection, &days()),
            "de",
            "a hidden clip starts no range"
        );
    }

    #[test]
    fn a_renamed_clip_stays_selected() {
        let mut selection = Selection::default();
        selection.toggle(&days(), Path::new("a"), None);
        selection.rename(Path::new("a"), Path::new("b"));
        selection.extend(&days(), Path::new("c"), None);
        assert_eq!(selected(&selection, &days()), "bc");
    }
}
