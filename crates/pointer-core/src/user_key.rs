//! Readable identity key for persistent sandbox volumes.
//!
//! Volume names must stay flat and match `[A-Za-z0-9_-]+` for envd. `user_key`
//! derives a human-readable key from the authenticated id, so on-disk
//! directories are easy to inspect and debug (`portal-fanwei1-home`).
//!
//! Sanitizing is lossy: distinct ids can collapse onto the same key (for
//! example `alice@x` and `alice_x` both become `alice-x`). That collision risk
//! is accepted in exchange for readability.
//!
//! Anonymous sessions share the fixed key `anon`; their containers and
//! temporary workspaces stay conversation-scoped elsewhere.

/// Fixed key for empty / missing session user ids.
pub const ANON_USER_KEY: &str = "anon";

/// Readable volume-safe key for `session_user_id`.
///
/// The id is trimmed and lowercased; every char outside `[a-z0-9_]` becomes
/// `-`, runs of `-` collapse to one, and leading/trailing `-` are trimmed.
/// Empty input — or input with nothing left after sanitizing — maps to
/// [`ANON_USER_KEY`].
pub fn user_key(session_user_id: &str) -> String {
    let trimmed = session_user_id.trim();
    if trimmed.is_empty() {
        return ANON_USER_KEY.to_string();
    }

    let mut key = String::with_capacity(trimmed.len());
    let mut last_was_dash = true; // also suppresses a leading '-'
    for c in trimmed.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' {
            key.push(c);
            last_was_dash = false;
        } else if !last_was_dash {
            key.push('-');
            last_was_dash = true;
        }
    }

    let key = key.trim_end_matches('-');
    if key.is_empty() {
        ANON_USER_KEY.to_string()
    } else {
        key.to_string()
    }
}

/// Host directory name for the persistent Home volume.
pub fn home_volume_name(session_user_id: &str) -> String {
    format!("{}-home", user_key(session_user_id))
}

/// Host directory name for the persistent Data volume.
pub fn data_volume_name(session_user_id: &str) -> String {
    format!("{}-data", user_key(session_user_id))
}

/// True when `name` is safe as an envd flat volume directory name.
pub fn is_volume_safe_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_id_is_anon() {
        assert_eq!(user_key(""), ANON_USER_KEY);
        assert_eq!(user_key("   "), ANON_USER_KEY);
        assert_eq!(home_volume_name(""), "anon-home");
        assert_eq!(data_volume_name(""), "anon-data");
    }

    #[test]
    fn same_id_is_stable() {
        assert_eq!(user_key("alice"), user_key("alice"));
        assert_eq!(user_key(" alice "), user_key("alice"));
        assert_eq!(user_key("Portal:Admin"), user_key("Portal:Admin"));
    }

    #[test]
    fn readable_keys_for_known_ids() {
        assert_eq!(user_key("portal:fanwei1"), "portal-fanwei1");
        assert_eq!(user_key("local-admin"), "local-admin");
        assert_eq!(user_key("Portal:Admin"), "portal-admin");
        assert_eq!(user_key("a@b/c d"), "a-b-c-d");
        assert_eq!(user_key("中文用户"), ANON_USER_KEY);
        assert_eq!(user_key(""), ANON_USER_KEY);
    }

    #[test]
    fn collapses_and_trims_dashes() {
        assert_eq!(user_key("  a..::b  "), "a-b");
        assert_eq!(user_key("--alice--"), "alice");
        assert_eq!(user_key("..."), ANON_USER_KEY);
    }

    #[test]
    fn volume_names_are_envd_safe() {
        for sample in [
            "alice@example.com",
            "portal:fanwei1",
            "local-admin",
            "a@b/c d",
            "中文用户",
            "",
            "   ",
            "Portal:Admin",
        ] {
            let key = user_key(sample);
            assert!(is_volume_safe_name(&key), "key {key:?} unsafe for {sample:?}");
            assert!(is_volume_safe_name(&home_volume_name(sample)));
            assert!(is_volume_safe_name(&data_volume_name(sample)));
        }
        assert_eq!(home_volume_name("portal:fanwei1"), "portal-fanwei1-home");
        assert_eq!(data_volume_name("portal:fanwei1"), "portal-fanwei1-data");
        assert!(!is_volume_safe_name("bad name"));
        assert!(!is_volume_safe_name("users/alice"));
    }
}
