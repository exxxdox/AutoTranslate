#[path = "../src/core.rs"]
mod core;

use core::{Gate, Phase, Queue, Segmenter, stable_prefix};
use std::time::{Duration, Instant};

#[test]
fn previews_require_a_stable_prefix_at_a_word_boundary() {
    assert_eq!(
        stable_prefix("I want to see you", "I want to see that"),
        "I want to see"
    );
    assert_eq!(stable_prefix("somewhere new", "someone new"), "");
    assert_eq!(
        stable_prefix("どうしてここに", "どうしてここに来たの"),
        "どうしてここに"
    );
}

#[test]
fn newer_preview_waits_and_late_results_cannot_roll_back() {
    let now = Instant::now();
    let expiry = now + Duration::from_secs(1);
    let mut gate = Gate::new(4);
    assert!(gate.accept(4, 1, Phase::Preview, now, expiry));
    assert!(!gate.accept(4, 2, Phase::Preview, now, expiry));
    assert!(gate.accept(4, 1, Phase::Final, now, expiry));
    assert!(!gate.accept(4, 1, Phase::Preview, now, expiry));
    assert!(gate.accept(4, 2, Phase::Final, now, expiry));
    assert!(!gate.accept(3, 3, Phase::Final, now, expiry));
    assert!(!gate.accept(4, 3, Phase::Final, expiry, expiry));
    assert!(gate.expire(expiry));
    assert!(!gate.accept(4, 1, Phase::Final, now, expiry));
}

#[test]
fn final_work_preempts_previews_and_the_queue_stays_bounded() {
    let mut queue = Queue::new(2);
    queue.push(1, Phase::Preview, "old preview");
    queue.push(1, Phase::Preview, "replacement");
    queue.push(2, Phase::Preview, "other");
    queue.push(1, Phase::Final, "final");
    assert_eq!(queue.pop(), Some("final"));
    assert_eq!(queue.pop(), Some("other"));
    assert_eq!(queue.pop(), None);
}

#[test]
fn speech_segment_previews_then_finishes_on_silence() {
    let mut segmenter = Segmenter::default();
    let frame = [0.2; 1600];
    let mut previews = Vec::new();
    for _ in 0..25 {
        if let Some(job) = segmenter.push(&frame, true) {
            assert_eq!(job.phase, Phase::Preview);
            previews.push(job);
        }
    }
    assert!(previews.len() >= 2);
    let mut final_job = None;
    for _ in 0..5 {
        final_job = segmenter.push(&[0.0; 1600], false).or(final_job);
    }
    let final_job = final_job.unwrap();
    assert_eq!(final_job.segment, previews[0].segment);
    assert_eq!(final_job.phase, Phase::Final);
    assert!(final_job.samples.len() > previews.last().unwrap().samples.len());
}
