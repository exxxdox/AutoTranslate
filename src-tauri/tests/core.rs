#[path = "../src/core.rs"]
mod core;

use core::{Gate, Queue, Segmenter};
use std::time::{Duration, Instant};

#[test]
fn late_or_duplicate_subtitles_cannot_restore_expired_text() {
    let now = Instant::now();
    let expiry = now + Duration::from_secs(1);
    let mut gate = Gate::new(4);
    assert!(gate.accept_revision(4, 1, 0, now, expiry, true));
    assert!(!gate.accept_revision(4, 1, 0, now, expiry, true));
    assert!(gate.accept_revision(4, 2, 0, now, expiry, true));
    assert!(!gate.accept_revision(3, 3, 0, now, expiry, true));
    assert!(!gate.accept_revision(4, 3, 0, expiry, expiry, true));
    assert_eq!(gate.expire(expiry), Some(0));
    assert!(!gate.accept_revision(4, 2, 0, now, expiry, true));
}

#[test]
fn a_delayed_final_can_replace_an_expired_draft_once() {
    let now = Instant::now();
    let expiry = now + Duration::from_secs(1);
    let mut gate = Gate::new(4);
    assert!(gate.accept_revision(4, 1, 1, now, expiry, false));
    assert!(gate.accept_revision(4, 1, 2, now, expiry, false));
    assert!(!gate.accept_revision(4, 1, 1, now, expiry, false));
    assert_eq!(gate.expire(expiry), Some(2));
    let final_expiry = expiry + Duration::from_secs(1);
    assert!(!gate.accept_revision(4, 1, 3, expiry, final_expiry, false));
    assert!(gate.accept_revision(4, 1, 3, expiry, final_expiry, true));
    assert_eq!(gate.expire(final_expiry), Some(0));
    assert!(!gate.accept_revision(
        4,
        1,
        4,
        final_expiry,
        final_expiry + Duration::from_secs(1),
        true
    ));
}

#[test]
fn live_audio_snapshots_and_final_audio_keep_the_same_segment() {
    let now = Instant::now();
    let mut segmenter = Segmenter::default();
    for _ in 0..8 {
        assert!(segmenter.push(&[0.2; 1600], true, now).is_none());
    }
    let preview = segmenter.preview().expect("first streaming sample");
    assert_eq!(preview.samples.len(), 12_800);
    assert!(segmenter.preview().is_none());
    let mut final_job = None;
    for _ in 0..5 {
        final_job = segmenter.push(&[0.0; 1600], false, now);
    }
    assert_eq!(final_job.unwrap().segment, preview.segment);
    assert!(segmenter.preview().is_none());
}

#[test]
fn a_final_evicts_a_draft_and_finals_stay_in_order() {
    let mut queue = Queue::new(3);
    queue.push_if_space("draft");
    assert_eq!(queue.push_final("first", |job| *job == "draft"), None);
    queue.push_if_space("draft");
    assert_eq!(
        queue.push_final("second", |job| *job == "draft"),
        Some("draft")
    );
    assert_eq!(queue.len(), 3);
    assert_eq!(queue.front(), Some(&"first"));
    assert_eq!(queue.pop(), Some("first"));
    assert_eq!(queue.pop(), Some("second"));
    assert_eq!(queue.pop(), Some("draft"));
}

#[test]
fn a_full_queue_of_finals_reports_the_evicted_job() {
    let mut queue = Queue::new(2);
    assert_eq!(queue.push_final("oldest", |_| false), None);
    assert_eq!(queue.push_final("next", |_| false), None);
    assert_eq!(queue.push_final("newest", |_| false), Some("oldest"));
    assert_eq!(queue.pop(), Some("next"));
    assert_eq!(queue.pop(), Some("newest"));
    assert_eq!(queue.pop(), None);
}

#[test]
fn a_preview_can_replace_a_pending_preview_but_cannot_evict_a_final() {
    let mut queue = Queue::new(2);
    queue.push_final("final", |_| false);
    queue.push_if_space("draft");
    queue.retain(|job| *job != "draft");
    queue.push_if_space("replacement");
    queue.push_if_space("dropped");
    assert_eq!(queue.pop(), Some("final"));
    assert_eq!(queue.pop(), Some("replacement"));
    assert_eq!(queue.pop(), None);
}

#[test]
fn no_final_job_is_created_before_the_silence_boundary() {
    let mut segmenter = Segmenter::default();
    let start = Instant::now();
    let speech_end = start + Duration::from_millis(2500);
    for index in 1..=25 {
        assert!(
            segmenter
                .push(
                    &[0.2; 1600],
                    true,
                    start + Duration::from_millis(index * 100)
                )
                .is_none()
        );
    }
    for index in 1..5 {
        assert!(
            segmenter
                .push(
                    &[0.0; 1600],
                    false,
                    speech_end + Duration::from_millis(index * 100)
                )
                .is_none()
        );
    }
    let job = segmenter
        .push(&[0.0; 1600], false, speech_end + Duration::from_millis(500))
        .unwrap();
    assert_eq!(job.segment, 1);
    assert_eq!(job.speech_end, speech_end);
    assert_eq!(job.speech_ms, 2500);
    assert_eq!(job.samples.len(), 27 * 1600);
}

#[test]
fn continuous_speech_emits_once_at_the_fifteen_second_limit() {
    let mut segmenter = Segmenter::default();
    let now = Instant::now();
    for _ in 0..149 {
        assert!(segmenter.push(&[0.2; 1600], true, now).is_none());
    }
    let job = segmenter.push(&[0.2; 1600], true, now).unwrap();
    assert_eq!(job.speech_ms, 15_000);
    assert_eq!(job.speech_end, now);
    assert!(segmenter.push(&[0.2; 1600], true, now).is_none());
}
