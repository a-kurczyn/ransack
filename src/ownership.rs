//! Owner, group and permission filters.

use nix::unistd::{Group, User};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum PermissionMatch {
    /// The mode is exactly these bits.
    #[default]
    Exactly,
    /// Every one of these bits is set.
    AllOf,
    /// At least one of these bits is set.
    AnyOf,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Permissions {
    pub bits: u32,
    pub kind: PermissionMatch,
}

impl Permissions {
    pub fn matches(&self, mode: u32) -> bool {
        let mode = mode & 0o7777;
        match self.kind {
            PermissionMatch::Exactly => mode == self.bits,
            PermissionMatch::AllOf => mode & self.bits == self.bits,
            PermissionMatch::AnyOf => mode & self.bits != 0,
        }
    }
}

/// Reads `644`, `4755`, `rw-r--r--` or `-rwsr-xr-x`.
pub fn parse_mode(text: &str) -> Result<u32, String> {
    let text = text.trim();
    let error = || format!("not a permission mode: {text} (try 644 or rw-r--r--)");
    if (3..=4).contains(&text.len()) && text.bytes().all(|b| matches!(b, b'0'..=b'7')) {
        return u32::from_str_radix(text, 8).map_err(|_| error());
    }
    let mut symbols: Vec<char> = text.chars().collect();
    // `ls -l` puts the file type first.
    if symbols.len() == 10 && matches!(symbols[0], '-' | 'd') {
        symbols.remove(0);
    }
    if symbols.len() != 9 {
        return Err(error());
    }
    let mut bits = 0;
    for (i, &symbol) in symbols.iter().enumerate() {
        let permission = 0o400 >> i;
        // The execute position of each class can also carry a special bit.
        let special = match i {
            2 => Some((0o4000, 's', 'S')),
            5 => Some((0o2000, 's', 'S')),
            8 => Some((0o1000, 't', 'T')),
            _ => None,
        };
        let expected = ['r', 'w', 'x'][i % 3];
        match special {
            _ if symbol == '-' => {}
            _ if symbol == expected => bits |= permission,
            Some((bit, lower, _)) if symbol == lower => bits |= bit | permission,
            Some((bit, _, upper)) if symbol == upper => bits |= bit,
            _ => return Err(error()),
        }
    }
    Ok(bits)
}

/// A user name or numeric id.
pub fn user_id(text: &str) -> Result<u32, String> {
    let text = text.trim();
    if let Ok(id) = text.parse() {
        return Ok(id);
    }
    match User::from_name(text) {
        Ok(Some(user)) => Ok(user.uid.as_raw()),
        _ => Err(format!("no such user: {text}")),
    }
}

/// A group name or numeric id.
pub fn group_id(text: &str) -> Result<u32, String> {
    let text = text.trim();
    if let Ok(id) = text.parse() {
        return Ok(id);
    }
    match Group::from_name(text) {
        Ok(Some(group)) => Ok(group.gid.as_raw()),
        _ => Err(format!("no such group: {text}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes() {
        assert_eq!(parse_mode("644"), Ok(0o644));
        assert_eq!(parse_mode(" 4755 "), Ok(0o4755));
        assert_eq!(parse_mode("rw-r--r--"), Ok(0o644));
        assert_eq!(parse_mode("-rwsr-xr-x"), Ok(0o4755));
        assert_eq!(parse_mode("rwxr-Sr-T"), Ok(0o3744));
        for bad in ["", "8", "64", "99999", "rw-r--r-", "wr-r--r--", "rwxrwxrwz"] {
            assert!(parse_mode(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn match_kinds() {
        let check = |kind, mode| Permissions { bits: 0o111, kind }.matches(mode);
        assert!(check(PermissionMatch::Exactly, 0o100111));
        assert!(!check(PermissionMatch::Exactly, 0o755));
        assert!(check(PermissionMatch::AllOf, 0o755));
        assert!(!check(PermissionMatch::AllOf, 0o744));
        assert!(check(PermissionMatch::AnyOf, 0o744));
        assert!(!check(PermissionMatch::AnyOf, 0o644));
    }

    #[test]
    fn names_and_numbers() {
        assert_eq!(user_id("root"), Ok(0));
        assert_eq!(group_id("root"), Ok(0));
        assert_eq!(user_id("12345"), Ok(12345));
        assert!(user_id("no-such-user-here").is_err());
        assert!(group_id("no-such-group-here").is_err());
    }
}
