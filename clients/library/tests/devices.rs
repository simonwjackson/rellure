use reader_library::*;
#[test]
fn membership_changes_and_double_admit() {
    let mut s = Seed::default();
    s.devices.waiting.push(Waiting {
        id: "p".into(),
        name: "Phone".into(),
        code: "012345".into(),
    });
    let l = InMemoryLibrary::new(s, Behavior::default());
    assert!(matches!(l.rename("Tablet").poll(),State::Ready(d) if d.name=="Tablet"));
    assert!(matches!(l.admit("p").poll(),State::Ready(d) if d.members.len()==1));
    assert_eq!(l.admit("p").poll(), State::Failed(Failure::NotFound));
    assert_eq!(l.remove("p").poll(), State::Failed(Failure::NotFound));
    let State::Ready(devices) = l.devices().poll() else {
        panic!("devices unavailable")
    };
    assert!(
        matches!(l.remove(&devices.members[0].id).poll(),State::Ready(d) if d.members.is_empty())
    );
}
#[test]
fn refusal_removes_only_the_waiting_request() {
    let mut seed = Seed::default();
    seed.devices.waiting.push(Waiting {
        id: "p".into(),
        name: "Phone".into(),
        code: "123456".into(),
    });
    let library = InMemoryLibrary::new(seed, Behavior::default());
    assert_eq!(library.remove("p").poll(), State::Ready(Devices::default()));
    assert_eq!(library.admit("p").poll(), State::Failed(Failure::NotFound));
    assert_eq!(library.remove("p").poll(), State::Failed(Failure::NotFound));
}
#[test]
fn pairing_gates_library() {
    let mut s = Seed::default();
    s.devices.join = JoinState::Waiting {
        code: "123456".into(),
    };
    let l = InMemoryLibrary::new(s, Behavior::default());
    assert_eq!(l.catalog().poll(), State::Failed(Failure::NotJoined));
    assert!(
        matches!(l.devices().poll(),State::Ready(d) if matches!(d.join,JoinState::Waiting{..}))
    );
}
