//! Port of tests/tst_playbackqueue.cpp (queue/shuffle/repeat/history).

use moodify_core::{PlaybackQueue, RepeatMode, Track};
use std::collections::HashSet;

fn make_track(title: &str, artist: &str) -> Track {
    Track::new(title, artist)
}

fn queue_of(tracks: &[Track], current: i32) -> PlaybackQueue {
    let mut q = PlaybackQueue::new();
    *q.queue_mut() = tracks.to_vec();
    q.set_current_index(current);
    q
}

fn tracks(pairs: &[(&str, &str)]) -> Vec<Track> {
    pairs.iter().map(|(t, a)| make_track(t, a)).collect()
}

#[test]
fn cycle_repeat_order() {
    assert_eq!(RepeatMode::Off.as_i32(), 0);
    assert_eq!(RepeatMode::All.as_i32(), 1);
    assert_eq!(RepeatMode::One.as_i32(), 2);
    assert_eq!(RepeatMode::Off.cycle(), RepeatMode::One);
    assert_eq!(RepeatMode::One.cycle(), RepeatMode::All);
    assert_eq!(RepeatMode::All.cycle(), RepeatMode::Off);
}

#[test]
fn sequential_next() {
    let mut q = queue_of(&tracks(&[("a", "A"), ("b", "B"), ("c", "C")]), 0);
    assert_eq!(q.pick_next_index(false, false), 1);
    q.set_current_index(1);
    assert_eq!(q.pick_next_index(false, false), 2);
    q.set_current_index(2);
    assert_eq!(q.pick_next_index(false, false), -1);
    assert_eq!(q.pick_next_index(false, true), 0);
}

#[test]
fn next_edge_cases() {
    let mut empty = PlaybackQueue::new();
    assert_eq!(empty.pick_next_index(false, false), -1);
    assert_eq!(empty.pick_next_index(true, true), -1);

    let mut single = queue_of(&tracks(&[("only", "Solo")]), 0);
    assert_eq!(single.pick_next_index(false, false), -1);
    assert_eq!(single.pick_next_index(false, true), 0);
    assert_eq!(single.pick_next_index(true, true), 0);
}

#[test]
fn shuffle_bag_is_permutation_of_others() {
    let mut q = queue_of(
        &tracks(&[
            ("a", "A1"),
            ("b", "A2"),
            ("c", "A3"),
            ("d", "A4"),
            ("e", "A5"),
        ]),
        0,
    );
    q.rebuild_shuffle_bag();
    assert_eq!(q.shuffle_bag().len(), 4);
    assert!(!q.shuffle_bag().contains(&0));
    let mut sorted = q.shuffle_bag().to_vec();
    sorted.sort_unstable();
    assert_eq!(sorted, vec![1, 2, 3, 4]);
}

#[test]
fn shuffle_exhausts_bag_then_stops() {
    let mut q = queue_of(
        &tracks(&[
            ("a", "A1"),
            ("b", "A2"),
            ("c", "A3"),
            ("d", "A4"),
            ("e", "A5"),
        ]),
        0,
    );
    q.rebuild_shuffle_bag();
    let mut visited = HashSet::new();
    loop {
        let next = q.pick_next_index(true, false);
        if next < 0 {
            break;
        }
        assert!(visited.insert(next), "index {next} visited twice");
        q.set_current_index(next);
    }
    assert_eq!(visited.len(), 4);
    assert!(!visited.contains(&0));
}

#[test]
fn shuffle_refills_under_repeat_all() {
    let mut q = queue_of(&tracks(&[("a", "A1"), ("b", "A2"), ("c", "A3")]), 0);
    q.rebuild_shuffle_bag();
    let n1 = q.pick_next_index(true, true);
    q.set_current_index(n1);
    let n2 = q.pick_next_index(true, true);
    q.set_current_index(n2);
    let next = q.pick_next_index(true, true);
    assert!(next >= 0 && next < q.size());
    assert_ne!(next, q.current_index());
}

#[test]
fn shuffle_avoids_same_artist_first() {
    let mut q = queue_of(
        &tracks(&[
            ("now", "Same"),
            ("x", "Same"),
            ("y", "Same"),
            ("z", "Different"),
        ]),
        0,
    );
    q.rebuild_shuffle_bag();
    assert!(!q.shuffle_bag().is_empty());
    assert_eq!(q.shuffle_bag()[0], 3);
}

#[test]
fn previous_walks_history_then_falls_back() {
    let mut q = queue_of(
        &tracks(&[("a", "A"), ("b", "B"), ("c", "C"), ("d", "D")]),
        0,
    );
    assert!(q.advance_to(2));
    q.set_current_index(2);
    assert!(q.advance_to(3));
    q.set_current_index(3);
    assert_eq!(q.navigation_history(), [0, 2]);
    assert_eq!(q.take_previous_index(false), 2);
    assert_eq!(q.take_previous_index(false), 0);
    assert_eq!(q.take_previous_index(false), 2);
}

#[test]
fn previous_at_start() {
    let mut q = queue_of(&tracks(&[("a", "A"), ("b", "B")]), 0);
    assert_eq!(q.take_previous_index(false), -1);
    assert_eq!(q.take_previous_index(true), 1);
}

#[test]
fn advance_to_validates_and_records() {
    let mut q = queue_of(&tracks(&[("a", "A"), ("b", "B")]), 0);
    assert!(!q.advance_to(-1));
    assert!(!q.advance_to(2));
    assert_eq!(q.current_index(), 0);
    assert!(q.advance_to(0));
    assert!(q.navigation_history().is_empty());
    assert!(q.advance_to(1));
    assert_eq!(q.navigation_history(), [0]);
}

#[test]
fn remove_at_remaps_state() {
    let current = make_track("current", "Cur");
    let mut q = queue_of(
        &tracks(&[
            ("first", "F"),
            ("second", "S"),
            ("third", "T"),
            ("current", "Cur"),
            ("fifth", "Fi"),
        ]),
        3,
    );
    q.rebuild_shuffle_bag();
    assert!(q.advance_to(1));
    q.set_current_index(1);
    assert!(q.advance_to(3));
    q.set_current_index(3);
    assert_eq!(q.navigation_history(), [3, 1]);

    assert!(q.remove_at(3).is_none()); // never remove the playing track
    assert!(q.remove_at(-1).is_none());
    assert!(q.remove_at(5).is_none());

    let removed = q.remove_at(0).expect("remove first");
    assert_eq!(removed.title, "first");
    assert_eq!(q.size(), 4);
    assert_eq!(q.current_index(), 2);
    assert_eq!(q.current_track().map(|t| t.title.as_str()), Some("current"));
    assert_eq!(q.navigation_history(), [2, 0]);
    let mut sorted_bag = q.shuffle_bag().to_vec();
    sorted_bag.sort_unstable();
    assert_eq!(sorted_bag, vec![0, 1, 3]);
    let _ = current;
}

#[test]
fn locate_track_adopts_context_and_appends() {
    let mut q = PlaybackQueue::new();
    let a = make_track("a", "A");
    let b = make_track("b", "B");
    let c = make_track("c", "C");
    assert_eq!(q.locate_track(&a, &[]), 0);
    assert_eq!(q.locate_track(&a, &[]), 0);
    assert_eq!(q.size(), 1);
    assert_eq!(q.locate_track(&b, &[a.clone(), b.clone(), c.clone()]), 1);
    assert_eq!(q.size(), 3);
    assert_eq!(q.locate_track(&c, &[]), 2);
}

#[test]
fn set_queue_keeps_current_track() {
    let b = make_track("b", "B");
    let mut q = queue_of(&tracks(&[("a", "A"), ("b", "B"), ("c", "C")]), 1);
    q.set_queue(&tracks(&[("x", "X"), ("b", "B"), ("y", "Y")]), &b, false);
    assert_eq!(q.current_index(), 1);
    assert_eq!(q.size(), 3);

    q.set_queue(&tracks(&[("x", "X"), ("y", "Y")]), &b, false);
    assert_eq!(q.current_index(), 0);
    assert_eq!(q.size(), 3);
    assert_eq!(q.queue()[0].title, "b");

    let mut idle = PlaybackQueue::new();
    idle.set_queue(&tracks(&[("x", "X")]), &b, false);
    assert_eq!(idle.current_index(), -1);
    assert_eq!(idle.size(), 1);
}

#[test]
fn set_queue_resets_history_and_shuffle_bag() {
    let b = make_track("b", "B");
    let mut q = queue_of(
        &tracks(&[("a", "A"), ("b", "B"), ("c", "C"), ("d", "D")]),
        1,
    );
    q.rebuild_shuffle_bag();
    assert!(q.advance_to(2));
    assert!(!q.navigation_history().is_empty());
    assert!(!q.shuffle_bag().is_empty());

    q.set_queue(&tracks(&[("x", "X"), ("b", "B"), ("y", "Y")]), &b, false);
    assert!(q.navigation_history().is_empty());
    assert!(q.shuffle_bag().is_empty());
    assert_eq!(q.current_index(), 1);

    q.advance_to(0);
    q.set_queue(
        &tracks(&[("p", "P"), ("q", "Q"), ("b", "B"), ("r", "R"), ("s", "S")]),
        &b,
        true,
    );
    assert!(q.navigation_history().is_empty());
    assert_eq!(q.current_index(), 2);
    assert_eq!(q.shuffle_bag().len(), 4);
    assert!(!q.shuffle_bag().contains(&2));
    for &index in q.shuffle_bag() {
        assert!(index >= 0 && index < q.size());
    }

    let mut idle = PlaybackQueue::new();
    idle.set_queue(&tracks(&[("x", "X"), ("y", "Y")]), &b, false);
    assert!(idle.shuffle_bag().is_empty());
    assert!(idle.navigation_history().is_empty());
    idle.set_queue(&tracks(&[("x", "X"), ("y", "X"), ("z", "Z")]), &b, true);
    assert_eq!(idle.shuffle_bag().len(), 3);
}

#[test]
fn upcoming_indices_lookahead() {
    let mut q = queue_of(
        &tracks(&[("a", "A"), ("b", "B"), ("c", "C"), ("d", "D"), ("e", "E")]),
        3,
    );
    assert_eq!(q.upcoming_indices(false, false, 3), vec![4]);
    assert_eq!(q.upcoming_indices(false, true, 3), vec![4, 0, 1]);
    assert!(q.upcoming_indices(false, true, 0).is_empty());

    q.rebuild_shuffle_bag();
    let shuffled = q.upcoming_indices(true, false, 2);
    assert_eq!(shuffled.len(), 2);
    assert_eq!(shuffled[0], q.shuffle_bag()[0]);
    assert_eq!(shuffled[1], q.shuffle_bag()[1]);
}

// --- move/insertNext semantics (C++-fixed behaviours from the changelog) --

#[test]
fn move_item_remaps_current_bag_and_history() {
    // Drag-reorder must keep shuffle+history pointing at the same tracks
    // ("reorder keeps history and shuffle"; upstream replaced the queue).
    let mut q = queue_of(
        &tracks(&[("a", "A"), ("b", "B"), ("c", "C"), ("d", "D")]),
        2,
    );
    assert!(q.advance_to(0));
    q.set_current_index(0);
    assert!(q.advance_to(2));
    q.set_current_index(2);
    // history [0, 2] -> after advanceTo(2) current=2; rebuild bag with current 2
    q.rebuild_shuffle_bag();
    assert!(q.move_item(2, 0));
    assert_eq!(
        q.queue()
            .iter()
            .map(|t| t.title.as_str())
            .collect::<Vec<_>>(),
        vec!["c", "a", "b", "d"]
    );
    assert_eq!(q.current_track().unwrap().title, "c");
    assert_eq!(q.current_index(), 0);
    // history was [2,0]; remapping in place: 2->0, 0->1 gives [0,1]
    assert_eq!(q.navigation_history(), [0, 1]);
    assert!(q.shuffle_bag().iter().all(|i| *i != q.current_index()));
    assert!(!q.move_item(0, 0));
    assert!(!q.move_item(-1, 2));
    assert!(!q.move_item(1, 9));
}

#[test]
fn insert_next_remaps_state() {
    let mut q = queue_of(&tracks(&[("a", "A"), ("b", "B"), ("c", "C")]), 0);
    assert!(q.advance_to(1));
    q.set_current_index(1);
    q.rebuild_shuffle_bag();
    let pos = q.insert_next(&make_track("next", "N"));
    assert_eq!(pos, 2);
    assert_eq!(q.queue()[2].title, "next");
    assert_eq!(q.current_index(), 1);
    assert_eq!(q.navigation_history(), [0]);
    assert!(q.shuffle_bag().iter().all(|i| *i >= 0 && *i < q.size()));
}

#[test]
fn history_capped_at_200() {
    let mut q = queue_of(&tracks(&[("a", "A"), ("b", "B")]), 0);
    for i in 0..250 {
        q.set_current_index(i % 2);
        q.record_current_in_navigation_history();
    }
    assert_eq!(q.navigation_history().len(), 200);
}
