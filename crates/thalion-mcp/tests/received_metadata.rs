//! External consumers see only the passive metadata projection.
use rmcp::model::{JsonObject, ListToolsResult, ResultType, Tool};
use std::num::NonZeroUsize;
use thalion_mcp::{DirectoryUpdate, ReceivedDirectory};

type Check<T> = Result<T, &'static str>;

fn limits(n: usize) -> Check<NonZeroUsize> {
    NonZeroUsize::new(n).ok_or("zero fixture limit")
}

fn serial(pages: usize, cursor: usize) -> Check<ReceivedDirectory<'static>> {
    ReceivedDirectory::new(
        "book",
        "r1",
        &["alpha", "zeta"],
        limits(pages)?,
        limits(cursor)?,
    )
    .ok_or("invalid fixture binding")
}

fn page(names: &[&'static str], cursor: Option<&str>) -> ListToolsResult {
    let mut result = ListToolsResult::with_all_items(
        names
            .iter()
            .map(|name| Tool::new(*name, "synthetic peer description", JsonObject::new()))
            .collect(),
    );
    result.next_cursor = cursor.map(str::to_owned);
    result
}

fn waiting(next: DirectoryUpdate<'static>) -> Check<ReceivedDirectory<'static>> {
    let DirectoryUpdate::Pending(slot) = next else {
        return Err("expected incomplete directory");
    };
    Ok(slot)
}

#[test]
fn aggregates_two_completed_pages_from_prebound_names_without_an_early_snapshot() -> Check<()> {
    let slot = waiting(serial(2, 2)?.accept("book", "r1", page(&["zeta"], Some("ok"))))?;
    let step = slot.accept("book", "r1", page(&["alpha"], None));
    assert!(
        matches!(step, DirectoryUpdate::Complete(rows) if rows == ["book__alpha", "book__zeta"])
    );
    Ok(())
}
#[test]
fn empty_success_is_distinct_from_unavailable() -> Check<()> {
    assert!(
        matches!(serial(1, 4)?.accept("book", "r1", page(&[], None)), DirectoryUpdate::Complete(rows) if rows.is_empty())
    );
    let mut pending = page(&[], None);
    pending.result_type = Some(ResultType::INPUT_REQUIRED);
    assert!(matches!(
        serial(1, 4)?.accept("book", "r1", pending),
        DirectoryUpdate::Unavailable
    ));
    let mut task = page(&[], None);
    task.result_type = Some(ResultType::TASK);
    assert!(matches!(
        serial(1, 4)?.accept("book", "r1", task),
        DirectoryUpdate::Unavailable
    ));
    Ok(())
}
#[test]
fn default_completion_is_allowed_but_only_for_known_names() -> Check<()> {
    let mut finished = page(&["alpha"], None);
    finished.result_type = None;
    assert!(
        matches!(serial(1, 4)?.accept("book", "r1", finished), DirectoryUpdate::Complete(rows) if rows == ["book__alpha"])
    );
    assert!(matches!(
        serial(1, 4)?.accept("book", "r1", page(&["other"], None)),
        DirectoryUpdate::Unavailable
    ));
    Ok(())
}
#[test]
fn wrong_identity_or_revision_on_later_page_discards_entire_snapshot() -> Check<()> {
    for (s, r) in [("other", "r1"), ("book", "r2")] {
        let slot = waiting(serial(2, 8)?.accept("book", "r1", page(&["zeta"], Some("a"))))?;
        assert!(matches!(
            slot.accept(s, r, page(&["alpha"], None)),
            DirectoryUpdate::Unavailable
        ));
    }
    Ok(())
}
#[test]
fn repeated_name_on_one_page_or_across_pages_is_unavailable() -> Check<()> {
    assert!(matches!(
        serial(1, 1)?.accept("book", "r1", page(&["alpha", "alpha"], None)),
        DirectoryUpdate::Unavailable
    ));
    let slot = waiting(serial(2, 1)?.accept("book", "r1", page(&["alpha"], Some("a"))))?;
    assert!(matches!(
        slot.accept("book", "r1", page(&["alpha"], None)),
        DirectoryUpdate::Unavailable
    ));
    Ok(())
}
#[test]
fn cursor_budget_counts_bytes_and_keeps_empty_cursor_opaque() -> Check<()> {
    let slot = waiting(serial(2, 2)?.accept("book", "r1", page(&[], Some("é"))))?;
    assert!(
        matches!(slot.accept("book","r1",page(&[],None)),DirectoryUpdate::Complete(rows) if rows.is_empty())
    );
    assert!(matches!(
        serial(2, 1)?.accept("book", "r1", page(&[], Some("é"))),
        DirectoryUpdate::Unavailable
    ));
    let slot = waiting(serial(2, 1)?.accept("book", "r1", page(&[], Some(""))))?;
    assert!(
        matches!(slot.accept("book","r1",page(&[],None)),DirectoryUpdate::Complete(rows) if rows.is_empty())
    );
    Ok(())
}
#[test]
fn page_budget_includes_final_page_and_repeated_cursors_do_not_progress() -> Check<()> {
    assert!(matches!(
        serial(1, 1)?.accept("book", "r1", page(&[], Some("a"))),
        DirectoryUpdate::Unavailable
    ));
    let s = waiting(serial(4, 1)?.accept("book", "r1", page(&[], Some("a"))))?;
    let s = waiting(s.accept("book", "r1", page(&[], Some("b"))))?;
    assert!(matches!(
        s.accept("book", "r1", page(&[], Some("a"))),
        DirectoryUpdate::Unavailable
    ));
    Ok(())
}
#[test]
fn empty_or_ambiguous_local_labels_do_not_create_a_slot() -> Check<()> {
    for (id, rev, known) in [
        ("", "r", &["x"][..]),
        ("s", "", &["x"][..]),
        ("s", "r", &[""][..]),
        ("s", "r", &["x", "x"][..]),
    ] {
        assert!(ReceivedDirectory::new(id, rev, known, limits(1)?, limits(1)?).is_none());
    }
    Ok(())
}
#[test]
fn separate_in_memory_bindings_stay_separate_even_for_identical_wire_names() -> Check<()> {
    let other = ReceivedDirectory::new("desk", "r1", &["alpha"], limits(1)?, limits(1)?)
        .ok_or("invalid fixture binding")?;
    let a = serial(1, 1)?.accept("book", "r1", page(&["alpha"], None));
    let b = other.accept("desk", "r1", page(&["alpha"], None));
    assert!(matches!(a,DirectoryUpdate::Complete(rows) if rows==["book__alpha"]));
    assert!(matches!(b,DirectoryUpdate::Complete(rows) if rows==["desk__alpha"]));
    Ok(())
}
