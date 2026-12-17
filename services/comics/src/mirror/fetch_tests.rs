use super::*;
use crate::mirror::{Index, Kind};

fn entry(id: &str) -> Entry {
    Entry {
        origin: "o".into(),
        id: id.into(),
        kind: Kind::Cbz,
        name: "x.cbz".into(),
        bytes: 1,
        modified_secs: 0,
        modified_nanos: 0,
        generation: "g".into(),
        digest: Some("d".repeat(64)),
    }
}

fn page(ids: &[&str], next: Option<&str>) -> Index {
    Index {
        items: ids.iter().map(|id| entry(id)).collect(),
        next: next.map(str::to_owned),
    }
}

fn peer() -> NodeId {
    "5866666666666666666666666666666666666666666666666666666666666666"
        .parse()
        .unwrap()
}

const A: &str = "000000000000000a";
const B: &str = "000000000000000b";
const C: &str = "000000000000000c";

#[test]
fn a_whole_index_from_an_older_server_is_one_page_in_any_order() {
    let mut pass = Pass::new(peer());
    pass.accept(page(&[C, A, B], None)).unwrap();
    assert_eq!(pass.cursor, Cursor::End);
    assert_eq!(pass.pending.len(), 3);
}

#[test]
fn pages_follow_a_cursor_that_moves_forward() {
    let mut pass = Pass::new(peer());
    pass.accept(page(&[A, B], Some(B))).unwrap();
    assert_eq!(pass.cursor, Cursor::After(B.into()));
    pass.pending.clear();
    assert!(!pass.finished());
    pass.accept(page(&[C], None)).unwrap();
    pass.pending.clear();
    assert!(pass.finished());
}

#[test]
fn a_page_that_does_not_move_forward_is_refused() {
    let after_b = || {
        let mut pass = Pass::new(peer());
        pass.accept(page(&[A, B], Some(B))).unwrap();
        pass
    };
    for bad in [
        page(&[B], Some(B)),                  // repeats the cursor
        page(&[A], None),                     // goes back
        page(&[], Some(C)),                   // empty, but claims more
        page(&[C], Some(B)),                  // cursor goes back
        page(&[C], Some("000000000000000d")), // cursor is not the last ID sent
    ] {
        assert!(after_b().accept(bad).is_err());
    }
    for bad in [
        page(&[A, C], Some(B)), // goes past its cursor
        page(&[B, A], Some(B)), // out of order
        page(&[A, A], Some(A)), // the same ID twice
    ] {
        assert!(Pass::new(peer()).accept(bad).is_err());
    }
}

#[test]
fn an_empty_last_page_ends_the_pass() {
    let mut pass = Pass::new(peer());
    pass.accept(page(&[], None)).unwrap();
    assert!(pass.finished());
    let mut pass = Pass::new(peer());
    pass.accept(page(&[A], Some(A))).unwrap();
    pass.pending.clear();
    pass.accept(page(&[], None)).unwrap();
    assert!(pass.finished());
}

#[test]
fn a_pass_reads_a_bounded_number_of_entries() {
    let mut pass = Pass::new(peer());
    pass.entries = MAX_PASS_ENTRIES;
    assert!(pass.accept(page(&[A], Some(A))).is_err());
}
