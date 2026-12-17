//! A second server joins an existing group from its own CLI. Both sides are
//! full server instances; the host's web RPC listens on a real TCP port.
use super::progress::{pair, wait_page, write};
use super::*;
use reader_node::JoinState;

pub(super) async fn listen(server: &mut Server) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let http = server.http.clone();
    let task = tokio::spawn(async move { axum::serve(listener, http).await.unwrap() });
    server.tasks.push(task.abort_handle());
    url
}

async fn closed_url() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    format!("http://{}", listener.local_addr().unwrap())
}

async fn failure(server: &Server, args: &[&str]) -> String {
    let output = server.cli_output(args).await;
    assert!(!output.status.success(), "{output:?}");
    String::from_utf8(output.stderr).unwrap()
}

/// The code shown on the joining server must be the one the host lists.
pub(super) async fn asked(host: &Server, replica: &Server, args: &[&str]) -> String {
    let output = replica.cli(args).await;
    let (shown, host_id) = output
        .lines()
        .find_map(|l| l.strip_prefix("waiting\t"))
        .and_then(|rest| rest.split_once('\t'))
        .expect("the replica shows a waiting code and the host id");
    assert_eq!(host_id, host.node.id().to_string());
    // A missing request and a different code fail differently. Neither
    // message prints a code.
    let listed = host.cli(&["waiting"]).await;
    let id = replica.node.id().to_string();
    let code = listed
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .find(|(_, rest)| rest.split_once('\t').map(|(member, _)| member) == Some(id.as_str()))
        .map(|(code, _)| code);
    let Some(code) = code else {
        panic!("the host lists no waiting request from the replica");
    };
    assert!(code == shown, "the host lists another code for the replica");
    shown.to_owned()
}

async fn state(node: &Node, want: JoinState) {
    while node.join_state().await != want {
        sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn second_server_joins_by_cli_and_shares_progress_across_restarts() {
    timeout(Duration::from_secs(40), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let mut host = Server::start(&dir.path().join("host"), &net).await;
        let url = listen(&mut host).await;
        write(&host, 2, 0).await;
        let replica = Server::start(&dir.path().join("replica"), &net).await;
        let code = asked(&host, &replica, &["join", &url]).await;

        // The request survives a restart of the joining server.
        replica.stop().await;
        let replica = Server::start(&dir.path().join("replica"), &net).await;
        assert_eq!(asked(&host, &replica, &["join", &url]).await, code);
        host.cli(&["admit", &code]).await;
        host.connect(&replica.node).await;
        assert!(replica
            .cli(&["members"])
            .await
            .contains(&host.node.id().to_string()));
        let revision = wait_page(&replica, 2).await;
        let revision = write(&replica, 3, revision).await["revision"]
            .as_u64()
            .unwrap();
        let host_revision = wait_page(&host, 3).await;
        assert!(failure(&replica, &["join", &url])
            .await
            .contains("already belongs to a group of 2 nodes"));

        // Both servers keep the group and keep syncing after restarts.
        replica.stop().await;
        write(&host, 4, host_revision).await;
        host.stop().await;
        let host = Server::start(&dir.path().join("host"), &net).await;
        let replica = Server::start(&dir.path().join("replica"), &net).await;
        assert_eq!(replica.node.join_state().await, JoinState::Joined);
        let next = wait_page(&replica, 4).await;
        assert!(next > revision);
        write(&replica, 5, next).await;
        wait_page(&host, 5).await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn join_changes_nothing_for_unavailable_host_held_places_or_existing_group() {
    timeout(Duration::from_secs(30), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        let mut host = Server::start(&dir.path().join("host"), &net).await;
        let url = listen(&mut host).await;
        let replica = Server::start(&dir.path().join("replica"), &net).await;

        let records = replica.node.records().await;
        let down = closed_url().await;
        assert!(failure(&replica, &["join", &down])
            .await
            .contains("cannot reach the host"));
        assert_eq!(replica.node.asking().await, None);
        assert_eq!(replica.node.records().await, records);

        // A server that already holds reading places joins only on request.
        write(&replica, 7, 0).await;
        let records = replica.node.records().await;
        assert!(failure(&replica, &["join", &url])
            .await
            .contains("--merge-progress"));
        assert_eq!(replica.node.asking().await, None);
        assert_eq!(replica.node.records().await, records);
        assert!(host.node.waiting().await.is_empty());
        let code = asked(&host, &replica, &["join", &url, "--merge-progress"]).await;
        host.cli(&["admit", &code]).await;
        host.connect(&replica.node).await;
        assert_eq!(wait_page(&host, 7).await, 1);

        // A server that hosts its own group is never moved into another.
        let other = Server::start(&dir.path().join("other"), &net).await;
        let phone = Node::open(dir.path().join("phone"), "Phone", Some(net.clone()))
            .await
            .unwrap();
        pair(&other, &phone).await;
        let records = other.node.records().await;
        assert!(failure(&other, &["join", &url])
            .await
            .contains("already belongs to a group of 2 nodes"));
        assert_eq!(other.node.records().await, records);
        assert!(host.node.waiting().await.is_empty());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn join_handles_refusal_expiry_unreachable_node_and_changed_host_identity() {
    timeout(Duration::from_secs(40), async {
        let dir = tempdir().unwrap();
        let net = InMemoryNetwork::new(Default::default());
        // The host's deadline is shorter than the replica's own, so the host
        // decides when a request expires. The test moves the shared clock
        // past it. A wall-clock 2 s lifetime counts whole seconds, so it
        // left only 1.0 to 2.0 s for every step that needs the request live.
        let lifetime = Duration::from_secs(60);
        let short = net.clone().with_pairing_lifetime(lifetime);
        let mut host = Server::start(&dir.path().join("host"), &short).await;
        let url = listen(&mut host).await;
        let mut stranger = Server::start(&dir.path().join("stranger"), &net).await;
        let other_url = listen(&mut stranger).await;
        let replica = Server::start(&dir.path().join("replica"), &net).await;

        // HTTP answers but the node network does not: the attempt waits.
        net.cut(host.node.id(), replica.node.id());
        assert!(replica
            .cli(&["join", &url])
            .await
            .contains("run join again to see the code"));
        net.restore(host.node.id(), replica.node.id());
        let refused = asked(&host, &replica, &["join", &url]).await;

        let shown = replica.node.asking().await;
        assert!(failure(&replica, &["join", &other_url])
            .await
            .contains("host identity changed"));
        assert_eq!(replica.node.asking().await, shown);
        assert!(stranger.node.waiting().await.is_empty());

        host.cli(&["refuse", &refused]).await;
        state(&replica.node, JoinState::Refused).await;
        let output = replica.cli(&["join", &url]).await;
        assert!(output.contains("previous request was refused"), "{output}");
        state(&replica.node, JoinState::Waiting).await;
        // Seconds resolution: 10 s short of the deadline is still live.
        net.advance_clock(lifetime - Duration::from_secs(10));
        assert_eq!(replica.node.join_state().await, JoinState::Waiting);
        net.advance_clock(Duration::from_secs(10));
        state(&replica.node, JoinState::Expired).await;
        let expired = host.node.records().await;
        let old = output.lines().nth(1).unwrap().split('\t').nth(1).unwrap();
        assert!(failure(&host, &["admit", old])
            .await
            .contains("no waiting device has that code"));
        assert_eq!(host.node.records().await, expired);

        let output = replica.cli(&["join", &url]).await;
        assert!(output.contains("previous request expired"), "{output}");
        let fresh = output.lines().nth(1).unwrap().split('\t').nth(1).unwrap();
        assert_ne!(fresh, old);
        host.cli(&["admit", fresh]).await;
        host.connect(&replica.node).await;
        assert!(!stranger
            .node
            .members()
            .await
            .iter()
            .any(|m| m.id == replica.node.id()));
    })
    .await
    .unwrap();
}
