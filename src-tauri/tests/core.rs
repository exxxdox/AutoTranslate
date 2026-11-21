#[path = "../src/core.rs"]
mod core;

use core::{Gate, Queue, Segmenter};
use std::time::{Duration, Instant};

#[test]
fn late_or_duplicate_subtitles_cannot_restore_expired_text() {
    let now = Instant::now();
    let expiry = now + Duration::from_secs(1);
    let mut gate = Gate::new(4);
    assert!(gate.accept(4, 1, now, expiry));
    assert!(!gate.accept(4, 1, now, expiry));
    assert!(gate.accept(4, 2, now, expiry));
    assert!(!gate.accept(3, 3, now, expiry));
    assert!(!gate.accept(4, 3, expiry, expiry));
    assert!(gate.expire(expiry));
    assert!(!gate.accept(4, 2, now, expiry));
}

#[test]
fn the_queue_discards_the_oldest_job_when_full() {
    let mut queue = Queue::new(2);
    queue.push("oldest");
    queue.push("next");
    queue.push("newest");
    assert_eq!(queue.pop(), Some("next"));
    assert_eq!(queue.pop(), Some("newest"));
    assert_eq!(queue.pop(), None);
}

#[test]
fn no_job_is_created_before_the_silence_boundary() {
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
    assert_eq!(job.samples.len(), 26 * 1600);
}

#[test]
fn continuous_speech_emits_once_at_the_six_second_limit() {
    let mut segmenter = Segmenter::default();
    let now = Instant::now();
    for _ in 0..59 {
        assert!(segmenter.push(&[0.2; 1600], true, now).is_none());
    }
    let job = segmenter.push(&[0.2; 1600], true, now).unwrap();
    assert_eq!(job.speech_ms, 6000);
    assert_eq!(job.speech_end, now);
    assert!(segmenter.push(&[0.2; 1600], true, now).is_none());
}
