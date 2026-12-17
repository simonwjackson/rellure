//! Poppler output stays inside the page budget and the free space reserve
//! while it is written.
use super::scratch::{classify, FailureKind, ScratchBudget};
use super::space::{DiskSpace, Reserve, Room};
use super::*;

const PDF: &str = "tests/fixtures/one-page.pdf";

#[test]
fn a_tool_is_stopped_when_it_writes_past_its_file_limit() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg("head -c 1000000 /dev/zero > \"$0\"")
        .arg(&out);

    let output =
        command_output_with_timeout(&mut command, Duration::from_secs(10), Some(1001)).unwrap();

    assert!(!output.status.success());
    assert!(std::fs::metadata(&out).unwrap().len() <= 1001);
    assert!(hit_file_limit(&output, &out, 1001));
}

fn render(dir: &Path, budget: &ScratchBudget, room: &Room) -> Result<PathBuf> {
    let source = Path::new(PDF);
    stage_pdf_page(source, dir, 1, 2800, budget.pdf_page_timeout, budget, room)
}

#[test]
fn a_page_larger_than_the_free_space_above_the_reserve_waits_for_space() {
    let dir = tempfile::tempdir().unwrap();
    let reserve = Reserve {
        bytes: 1_000,
        space: DiskSpace::Quota(3_000),
    };
    let room = Room::keeping(dir.path(), Some(&reserve));

    let error = render(dir.path(), &ScratchBudget::default(), &room).unwrap_err();

    assert_eq!(classify(&error), FailureKind::Io, "{error:#}");
    assert!(
        !dir.path().join("page.jpg").exists(),
        "the cut page is removed"
    );
}

#[test]
fn a_page_larger_than_the_page_budget_is_over_budget() {
    let dir = tempfile::tempdir().unwrap();
    let budget = ScratchBudget {
        max_page_bytes: 2_000,
        ..Default::default()
    };

    let error = render(dir.path(), &budget, &Room::unlimited()).unwrap_err();

    assert_eq!(classify(&error), FailureKind::Budget, "{error:#}");
    assert!(!dir.path().join("page.jpg").exists());
}

#[test]
fn a_page_that_fits_is_claimed_from_the_room() {
    let dir = tempfile::tempdir().unwrap();
    let reserve = Reserve {
        bytes: 0,
        space: DiskSpace::Quota(64 << 20),
    };
    let room = Room::keeping(dir.path(), Some(&reserve));

    let page = render(dir.path(), &ScratchBudget::default(), &room).unwrap();

    let written = std::fs::metadata(page).unwrap().len();
    assert!(written > 3_000, "the reserve test needs a larger page");
    // The room's allowance now counts the rendered page as used.
    assert_eq!(room.allowance().unwrap(), (64 << 20) - written);
}
