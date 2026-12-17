//! Words the reader shows in place of content: on home in place of the
//! library, and in a reader in place of a page or a chapter.
use reader_library::Failure;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Notice {
    pub title: String,
    pub body: String,
    /// Set apart, one per row: folders, for example.
    pub lines: Vec<String>,
}

/// What the reader says in place of content it cannot show (R22). `what`
/// is the content in one word: page, chapter, book. A `failure` of `None`
/// is content that came and could not be read.
pub fn missing(what: &str, failure: Option<&Failure>) -> Notice {
    let (title, body) = match failure {
        Some(Failure::NotOnDevice | Failure::Unreachable { .. }) => (
            format!("This {what} is not on this device"),
            "The reader cannot fetch it now. Your place is kept.",
        ),
        Some(Failure::NotFound) => (
            format!("This {what} is missing"),
            "The server does not have it. Your place is kept.",
        ),
        Some(Failure::Unavailable | Failure::NotJoined) | None => (
            format!("This {what} cannot be shown"),
            "The reader could not read it. Your place is kept.",
        ),
    };
    Notice {
        title,
        body: body.into(),
        lines: vec![],
    }
}

/// What the options sheet of an item says while its place is not on the
/// device: a save failed, and the reader tries again.
pub const PLACE_NOT_SAVED: &str = "This place is not saved yet. The reader will try again.";
/// The same on the Text sheet, for the text size and the page colour.
pub const SETTINGS_NOT_SAVED: &str = "These settings are not saved yet. The reader will try again.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_that_cannot_be_fetched_says_so_and_keeps_the_place() {
        let server = Failure::Unreachable {
            server: "Hub".into(),
        };
        for failure in [Failure::NotOnDevice, server] {
            let said = missing("page", Some(&failure));
            assert_eq!(said.title, "This page is not on this device");
            let body = "The reader cannot fetch it now. Your place is kept.";
            assert_eq!(said.body, body);
        }
        let gone = missing("chapter", Some(&Failure::NotFound));
        assert_eq!(gone.title, "This chapter is missing");
        assert_eq!(
            missing("book", None),
            missing("book", Some(&Failure::Unavailable))
        );
        assert!(missing("book", None).body.ends_with("Your place is kept."));
    }
}
