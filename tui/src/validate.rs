//! the checks that can be made without the backend. each returns the message
//! to show under the field, or nothing if the value is fine.

// the same list the backend's validate uses, so a name is refused here first
const RESERVED: &[&str] = &[
    "root", "bin", "daemon", "adm", "sync", "shutdown", "halt", "mail", "operator", "games", "ftp",
    "nobody", "wheel", "sddm", "gdm", "polkitd", "dbus",
];

pub fn username(name: &str) -> Option<String> {
    if name.is_empty() {
        return Some("Enter a username.".into());
    }
    if name.len() > 32 {
        return Some("32 characters at most.".into());
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap();
    if !(first.is_ascii_lowercase() || first == '_') {
        return Some("Starts with a lowercase letter or an underscore.".into());
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-') {
        return Some("Lowercase letters, digits, hyphens and underscores only.".into());
    }
    if RESERVED.contains(&name) || name.starts_with("systemd-") {
        return Some(format!("{name} is a system name."));
    }
    None
}

pub fn full_name(name: &str) -> Option<String> {
    // these two separate fields in /etc/passwd
    if name.contains(':') || name.contains(',') || name.chars().any(char::is_control) {
        return Some("No colons or commas.".into());
    }
    if name.chars().count() > 100 {
        return Some("100 characters at most.".into());
    }
    None
}

pub fn password(password: &str) -> Option<String> {
    if password.is_empty() {
        return Some("Enter a password.".into());
    }
    None
}

pub fn password_repeat(password: &str, repeat: &str) -> Option<String> {
    if password != repeat {
        return Some("The passwords don't match.".into());
    }
    None
}

pub fn passphrase(passphrase: &str) -> Option<String> {
    if passphrase.is_empty() {
        return Some("Enter a passphrase.".into());
    }
    // the backend's limit, which is what the prompt at boot takes
    if passphrase.len() > 512 {
        return Some("512 bytes at most.".into());
    }
    None
}

pub fn passphrase_repeat(passphrase: &str, repeat: &str) -> Option<String> {
    if passphrase != repeat {
        return Some("The passphrases don't match.".into());
    }
    None
}

pub fn hostname(name: &str) -> Option<String> {
    if name.is_empty() {
        return Some("Enter a hostname.".into());
    }
    if name.len() > 63 {
        return Some("63 characters at most.".into());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Some("Lowercase letters, digits and hyphens only.".into());
    }
    if name.starts_with('-') || name.ends_with('-') {
        return Some("Can't start or end with a hyphen.".into());
    }
    None
}

/// a starting username from the full name: its first word, reduced to what a username allows
pub fn suggest_username(full_name: &str) -> String {
    let first = full_name.split_whitespace().next().unwrap_or("");
    let name: String = first
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .skip_while(char::is_ascii_digit)
        .take(32)
        .collect();
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usernames() {
        assert!(username("sam").is_none());
        assert!(username("_svc-1").is_none());
        assert!(username("").is_some());
        assert!(username("Sam").is_some());
        assert!(username("1abc").is_some());
        assert!(username("a b").is_some());
        assert!(username("root").is_some());
        assert!(username("systemd-network").is_some());
        assert!(username(&"a".repeat(33)).is_some());
        assert!(username(&"a".repeat(32)).is_none());
    }

    #[test]
    fn hostnames() {
        assert!(hostname("quartz").is_none());
        assert!(hostname("quartz-1").is_none());
        assert!(hostname("").is_some());
        assert!(hostname("-a").is_some());
        assert!(hostname("a-").is_some());
        assert!(hostname("a.b").is_some());
        assert!(hostname("Quartz").is_some());
        assert!(hostname("my laptop").is_some());
        assert!(hostname(&"a".repeat(64)).is_some());
        assert!(hostname(&"a".repeat(63)).is_none());
    }

    #[test]
    fn passwords() {
        assert!(password("").is_some());
        assert!(password("x").is_none());
        assert!(password_repeat("a", "b").is_some());
        assert!(password_repeat("a", "a").is_none());
    }

    #[test]
    fn passphrases() {
        assert!(passphrase("").is_some());
        assert!(passphrase("correct horse").is_none());
        assert!(passphrase(&"a".repeat(512)).is_none());
        assert!(passphrase(&"a".repeat(513)).is_some());
        assert!(passphrase_repeat("a", "A").is_some());
        assert!(passphrase_repeat("a b", "a b").is_none());
    }

    #[test]
    fn full_names() {
        assert!(full_name("Sam Example").is_none());
        assert!(full_name("").is_none());
        assert!(full_name("a:b").is_some());
        assert!(full_name("a,b").is_some());
    }

    #[test]
    fn suggestions() {
        assert_eq!(suggest_username("Sam Example"), "sam");
        assert_eq!(suggest_username("  Zoë O'Neil"), "zo");
        assert_eq!(suggest_username("9lives"), "lives");
        assert_eq!(suggest_username(""), "");
    }
}
