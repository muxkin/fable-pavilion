use super::*;

#[test]
fn only_a_known_control_relays_explicit_revocation_retires_the_old_peers() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("state");
    let origin = "https://relay.example";
    let mut store = Store::open(&path)?;
    crate::state::remember_origin(&path, origin)?;
    let peer = Keypair::generate_ed25519().public().to_peer_id();
    let invite = store.mint_pairing(None)?;
    store.pair(&hash(&invite.code), "browser", peer)?;
    let ticket = store.device(peer)?.unwrap().ticket;
    let db = Arc::new(Mutex::new(store));
    let revoked = CloseFrame {
        code: CloseCode::Policy,
        reason: "Desktop authorization revoked".into(),
    };
    for (lane, service, registered, code, reason) in [
        (
            Lane::Control,
            origin,
            true,
            CloseCode::Restart,
            "Host reconnected",
        ),
        (Lane::Control, origin, true, CloseCode::Policy, "Rejected"),
        (
            Lane::Control,
            origin,
            true,
            CloseCode::Normal,
            revoked.reason.as_str(),
        ),
        (
            Lane::Bulk,
            origin,
            true,
            revoked.code,
            revoked.reason.as_str(),
        ),
        (
            Lane::Control,
            "https://other.example",
            false,
            revoked.code,
            revoked.reason.as_str(),
        ),
    ] {
        let frame = CloseFrame {
            code,
            reason: reason.to_owned().into(),
        };
        handle_relay_close(&db, lane, service, registered, Some(&frame))?;
    }
    handle_relay_close(&db, Lane::Control, origin, true, None)?;
    assert_eq!(read_routes(&db)?[0].ticket, ticket);
    assert!(!db.lock().unwrap().relay_revoked);

    handle_relay_close(&db, Lane::Control, origin, true, Some(&revoked))?;
    let fresh = db.lock().unwrap().mint_pairing(None)?;
    handle_relay_close(&db, Lane::Control, origin, false, Some(&revoked))?;
    assert!(db.lock().unwrap().relay_revoked);
    drop(db);
    let mut reopened = Store::open(&path)?;
    assert!(reopened.device(peer)?.is_none());
    assert!(!reopened.has_paired_device()?);
    assert_eq!(reopened.routes()?.len(), 1);
    assert!(reopened.pairing_pending(&fresh)?);
    reopened.pair(&hash(&fresh.code), "new authorization", peer)?;
    assert_ne!(reopened.device(peer)?.unwrap().ticket, ticket);
    let db = Arc::new(Mutex::new(reopened));
    handle_relay_close(&db, Lane::Control, origin, false, Some(&revoked))?;
    assert!(read_routes(&db)?.is_empty());
    Ok(())
}
