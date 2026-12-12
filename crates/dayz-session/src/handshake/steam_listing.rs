//! The SDK owns master registration and the heartbeat schedule. An advertised
//! server must be ready to answer queries and have a current Steam identity.
#[derive(Debug, Default)]
pub(super) struct Listing {
    active_id: Option<u64>,
}

#[derive(Debug, PartialEq)]
pub(super) enum Change {
    Enable,
    Disable,
    Replace,
    Unchanged,
}

impl Listing {
    pub(super) fn update(&mut self, logged_on: bool, id: u64) -> Change {
        let next = (logged_on && id != 0).then_some(id);
        match (std::mem::replace(&mut self.active_id, next), next) {
            (None, Some(_)) => Change::Enable,
            (Some(_), None) => Change::Disable,
            (Some(old), Some(new)) if old != new => Change::Replace,
            _ => Change::Unchanged,
        }
    }
}

#[test]
fn listing_tracks_steam_logon_identity_changes_and_shutdown() {
    let mut listing = Listing::default();
    assert_eq!(listing.update(false, 42), Change::Unchanged);
    assert_eq!(listing.update(true, 0), Change::Unchanged);
    assert_eq!(listing.update(true, 42), Change::Enable);
    assert_eq!(listing.update(true, 42), Change::Unchanged);
    assert_eq!(listing.update(false, 42), Change::Disable);
    assert_eq!(listing.update(true, 42), Change::Enable);
    assert_eq!(listing.update(true, 43), Change::Replace);
    assert_eq!(listing.update(false, 0), Change::Disable);
    assert_eq!(listing.update(false, 0), Change::Unchanged);
}
