#![cfg(test)]

use std::collections::HashSet;

use wavesprig_core::EndpointState;
use wavesprig_identify::{SessionActivated, SessionId, SessionState};
use wavesprig_win::{Endpoints, SessionScanner};
use windows::Win32::Media::Audio::AUDCLNT_E_SERVICE_NOT_RUNNING;

#[test]
fn sessions_scan_consistently_and_report_levels() {
    let endpoints = Endpoints::new().unwrap();
    for info in endpoints.list().unwrap() {
        if info.state != EndpointState::Active {
            continue;
        }
        let mut scanner = match SessionScanner::new(&endpoints, info.id, || {}) {
            Err(e) if e.code() == AUDCLNT_E_SERVICE_NOT_RUNNING => {
                eprintln!("audio service is not running; skipped");
                return;
            }
            scanner => scanner.unwrap(),
        };
        let first = scanner.scan().unwrap();
        let second = scanner.scan().unwrap();
        assert!(first.started <= first.finished && first.finished <= second.started);
        assert!(second.started <= second.finished);
        let mut activated: Vec<SessionActivated> = Vec::new();
        scanner.take_notifications(&mut activated);
        let listed: HashSet<_> = [&first, &second]
            .iter()
            .flat_map(|s| s.sessions.iter().map(|s| s.id))
            .collect();
        assert!(activated.iter().all(|a| listed.contains(&a.id)));
        for snapshot in [&first, &second] {
            let ids: HashSet<_> = snapshot.sessions.iter().map(|s| s.id).collect();
            assert_eq!(ids.len(), snapshot.sessions.len(), "{}", info.friendly_name);
        }
        for s in &second.sessions {
            if let Some(previous) = first.sessions.iter().find(|p| p.id == s.id) {
                assert_eq!(previous.app, s.app, "{}", info.friendly_name);
            }
            let level = scanner.level(s.id).unwrap();
            if s.state == SessionState::Expired {
                assert_eq!(level, None);
            }
            assert!(level.is_none_or(|p| (0.0..=1.0).contains(&p)), "{level:?}");
        }
        assert_eq!(scanner.level(SessionId::new(u64::MAX)).unwrap(), None);
    }
}

#[test]
fn session_ids_are_never_reused_across_scanners() {
    let endpoints = Endpoints::new().unwrap();
    let Some(endpoint) = endpoints.default_endpoint().unwrap() else {
        eprintln!("no default endpoint; skipped");
        return;
    };
    let ids = |scanner: &mut SessionScanner| -> HashSet<SessionId> {
        scanner
            .scan()
            .unwrap()
            .sessions
            .iter()
            .map(|s| s.id)
            .collect()
    };
    let scanner = || match SessionScanner::new(&endpoints, endpoint, || {}) {
        Err(e) if e.code() == AUDCLNT_E_SERVICE_NOT_RUNNING => None,
        scanner => Some(scanner.unwrap()),
    };
    let (Some(mut a), Some(mut b)) = (scanner(), scanner()) else {
        eprintln!("audio service is not running; skipped");
        return;
    };
    assert!(ids(&mut a).is_disjoint(&ids(&mut b)));
}
