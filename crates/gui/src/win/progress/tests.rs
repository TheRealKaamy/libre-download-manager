use super::*;

fn pv(received: u64, speed: f64) -> ProgressView {
    ProgressView {
        id: ItemId(1),
        phase: ldm_ipc::api::Phase::Downloading,
        name: None,
        total: Some(10_000_000),
        received,
        durable: received,
        speed,
        eta_secs: None,
        resumable: true,
        live: 1,
        attempt: 1,
        spans: vec![],
    }
}

#[test]
fn live_counter_moves_between_samples_and_never_backwards() {
    let mut l = Live::new(&pv(1_000_000, 1_000_000.0));
    let t0 = l.at;
    let mut last = 0;
    for i in 1..=6 {
        let (r, _) = l.advance(t0 + Duration::from_millis(33 * i), Some(10_000_000));
        assert!(r >= last, "went backwards");
        last = r;
    }
    assert!(last > 1_000_000 && last < 1_250_000, "{last}");
    // A sample below the shown value: hold, don't jump back.
    l.sample(&pv(1_050_000, 1_000_000.0));
    let (r, _) = l.advance(t0 + Duration::from_millis(240), Some(10_000_000));
    assert!(r >= last);
}

#[test]
fn speed_eases_toward_new_samples() {
    let mut l = Live::new(&pv(0, 1_000_000.0));
    l.sample(&pv(200_000, 2_000_000.0));
    let t = l.frame;
    let (_, s1) = l.advance(t + Duration::from_millis(33), None);
    assert!(s1 > 1_000_000.0 && s1 < 1_200_000.0, "{s1}");
    // One long frame counts as at most 1 s of easing.
    let (_, s2) = l.advance(t + Duration::from_millis(1500), None);
    assert!(s2 > 1_850_000.0, "{s2}");
    let (_, s3) = l.advance(t + Duration::from_millis(2500), None);
    assert!(s3 > 1_980_000.0, "{s3}");
}

#[test]
fn limit_form_round_trips() {
    assert_eq!(limit_form(Some(2_000_000)), (2, 1));
    assert_eq!(limit_form(Some(250_000)), (250, 0));
    assert_eq!(limit_form(None), (500, 0));
}
