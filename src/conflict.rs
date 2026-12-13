use crate::fs::Stamp;

/// What an editor tab should do when it re-checks its file on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Nothing,
    Reload,
    AskKeepOrUse,
    MarkDeleted,
}

/// `disk` is the file's stamp now (None = gone); `loaded` is the stamp we last read or wrote.
pub fn decide(dirty: bool, disk: Option<Stamp>, loaded: Stamp) -> Action {
    match disk {
        None => Action::MarkDeleted,
        Some(d) if d == loaded => Action::Nothing,
        Some(_) if dirty => Action::AskKeepOrUse,
        Some(_) => Action::Reload,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decide_table() {
        let a = Stamp { mtime_ns: 1, size: 1 };
        let b = Stamp { mtime_ns: 2, size: 1 };
        assert_eq!(decide(false, None, a), Action::MarkDeleted);
        assert_eq!(decide(true, None, a), Action::MarkDeleted);
        assert_eq!(decide(false, Some(a), a), Action::Nothing);
        assert_eq!(decide(true, Some(a), a), Action::Nothing);
        assert_eq!(decide(false, Some(b), a), Action::Reload);
        assert_eq!(decide(true, Some(b), a), Action::AskKeepOrUse);
    }
}
