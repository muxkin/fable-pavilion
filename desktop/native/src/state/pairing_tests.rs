use super::*;

#[test]
fn only_the_invitation_expires_and_repairing_replaces_the_old_ticket() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut store = Store::open(&temp.path().join("state"))?;
    let peer = Keypair::generate_ed25519().public().to_peer_id();
    let invitation = store.mint_pairing(None)?;
    assert!(invitation.expires_at <= now() + 5 * 60_000);
    store.pair(&hash(&invitation.code), "browser", peer)?;
    assert!(
        store
            .pair(&hash(&invitation.code), "browser", peer)
            .is_err()
    );
    let first = store.device(peer)?.unwrap();
    let next = store.mint_pairing(None)?;
    store.pair(&hash(&next.code), "browser", peer)?;
    let routes = store.routes()?;
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0].expires, PERMANENT_DEVICE_EXPIRY);
    assert_ne!(routes[0].ticket, first.ticket);

    let expired = store.mint_pairing(None)?;
    store.db.execute("UPDATE pairing SET expires=0", [])?;
    assert!(store.pair(&hash(&expired.code), "browser", peer).is_err());
    assert_eq!(store.device(peer)?.unwrap().ticket, routes[0].ticket);
    Ok(())
}

#[test]
fn reopening_preserves_only_current_peer_bound_authorizations() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("state");
    let mut store = Store::open(&path)?;
    let future = now() + 86_400_000;
    let mut legacy_pair = |name: &str, expiry: i64, revoked: bool| -> Result<(PeerId, Device)> {
        let peer = Keypair::generate_ed25519().public().to_peer_id();
        let invitation = store.mint_pairing(None)?;
        store.pair(&hash(&invitation.code), name, peer)?;
        let device = store.device(peer)?.unwrap();
        store.db.execute(
            "UPDATE devices SET expires=?1, revoked=?2 WHERE id=?3",
            params![expiry, revoked, device.id],
        )?;
        Ok((peer, device))
    };
    let (peer, device) = legacy_pair("current", future, false)?;
    legacy_pair("expired", 1, false)?;
    legacy_pair("revoked", future, true)?;
    store.db.execute(
        "INSERT INTO devices (id,name,token_hash,created,expires) VALUES ('unbound','legacy','hash',0,?1)",
        [future],
    )?;
    drop(store);

    for _ in 0..2 {
        let reopened = Store::open(&path)?;
        let routes = reopened.routes()?;
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].expires, PERMANENT_DEVICE_EXPIRY);
        assert_eq!(routes[0].ticket, device.ticket);
        assert_eq!(reopened.device(peer)?.unwrap().id, device.id);
        let expiry = |name: &str| {
            reopened
                .db
                .query_row("SELECT expires FROM devices WHERE name=?1", [name], |r| {
                    r.get::<_, i64>(0)
                })
        };
        assert_eq!(expiry("expired")?, 1);
        assert_eq!(expiry("revoked")?, future);
        assert_eq!(expiry("legacy")?, future);
    }
    Ok(())
}
