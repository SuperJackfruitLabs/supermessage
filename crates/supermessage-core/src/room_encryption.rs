//! Saying when a room is not end-to-end encrypted.
//!
//! Rooms are created encrypted, with one deliberate exception: a room this
//! app creates with an agent among the invitees is left in the clear
//! (`core::session::encrypt_from_birth` says why). Rooms made elsewhere can be
//! unencrypted too. Either way the reader is owed the fact, twice: once
//! before the room exists, where they can still decide not to make it
//! ([`new_room_notice`]), and for as long as they are in it
//! ([`not_encrypted_label`], drawn in the room's header from
//! `RoomSummary::encrypted`).
//!
//! The copy lives here, and not in each host, because it is a statement
//! about what the homeserver can read. Three hosts wording a security fact
//! three ways is not a design difference.
//!
//! Nothing here decides which rooms are encrypted. It reports.

/// What a room's header says when the room is known to be unencrypted.
pub const NOT_ENCRYPTED: &str = "Not encrypted";

/// The header's words for a room's encryption state, or `None` when there is
/// nothing to say.
///
/// Only a room **known** to be in the clear is marked. An encrypted room says
/// nothing, as it always has, and neither does a room whose state has not
/// arrived (`None`): a warning that flickers on every room while it loads
/// teaches the reader to ignore the one that is true.
pub fn not_encrypted_label(encrypted: Option<bool>) -> Option<String> {
    match encrypted {
        Some(false) => Some(NOT_ENCRYPTED.to_string()),
        Some(true) | None => None,
    }
}

/// What to tell the reader before a room is created unencrypted.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct NewRoomNotice {
    pub title: String,
    pub body: String,
}

/// The notice for a room about to be created with `invite`, or `None` when
/// the room will be encrypted and there is nothing to warn about.
///
/// Asks the same rule `Session::create_room` applies, so the notice and the
/// room cannot disagree.
pub fn new_room_notice(invite: &[String]) -> Option<NewRoomNotice> {
    if crate::session::encrypt_from_birth(invite) {
        return None;
    }
    Some(NewRoomNotice {
        title: "This conversation will not be encrypted".to_string(),
        body: "A room created with an agent is not end-to-end encrypted, because some agents \
               cannot read encrypted rooms. The homeserver can read what is said in it."
            .to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_room_known_to_be_in_the_clear_is_marked() {
        assert_eq!(
            not_encrypted_label(Some(false)).as_deref(),
            Some("Not encrypted")
        );
        assert_eq!(not_encrypted_label(Some(true)), None);
        // Not known yet is not a claim either way.
        assert_eq!(not_encrypted_label(None), None);
    }

    #[test]
    fn a_room_that_will_be_encrypted_has_no_notice() {
        assert_eq!(new_room_notice(&[]), None);
        assert_eq!(new_room_notice(&["@someone:example.org".to_string()]), None);
    }

    #[test]
    fn a_room_created_with_an_agent_is_announced_before_it_exists() {
        let notice = new_room_notice(&["@agent_one:example.org".to_string()])
            .expect("an unencrypted room is never created unannounced");
        assert!(notice.title.contains("not be encrypted"));
        assert!(notice.body.contains("not end-to-end encrypted"));
    }

    #[test]
    fn the_notice_follows_the_rule_that_creates_the_room() {
        // The two are one decision read twice: whatever `create_room` leaves
        // in the clear is announced, and nothing else is.
        for invite in [
            vec![],
            vec!["@someone:example.org".to_string()],
            vec!["@agent_one:example.org".to_string()],
            vec![
                "@someone:example.org".to_string(),
                "@agent_two:example.org".to_string(),
            ],
            vec!["@someone:agent_host.example".to_string()],
        ] {
            assert_eq!(
                new_room_notice(&invite).is_none(),
                crate::session::encrypt_from_birth(&invite),
                "{invite:?}"
            );
        }
    }
}
