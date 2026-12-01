use super::*;
use crate::services::{
    terminal::{Exit, InteractionError, Phase, TerminalControl},
    workspace::{OpenTab, Program, TabState, Workspace, WorkspaceFull},
};
use ruserbox_terminal::{Key, Modifiers};

fn tab(login: Login, policy: ConnectionPolicy) -> OpenTab {
    OpenTab {
        login,
        route: ConnectionRoute::default(),
        policy,
        terminal_type: "vt100".into(),
        size: PtySize {
            columns: 48,
            rows: 12,
            pixel_width: 0,
            pixel_height: 0,
        },
        program: Program::Shell,
    }
}

pub(super) async fn ready(
    mut state: tokio::sync::watch::Receiver<TabState>,
) -> Arc<TerminalControl> {
    loop {
        {
            let state = state.borrow_and_update();
            match &*state {
                TabState::Opening => {}
                TabState::Terminal(control) => return control.clone(),
                TabState::Failed(error) => panic!("workspace connection failed: {error:?}"),
                TabState::Cancelled => panic!("workspace connection was cancelled"),
            }
        }
        state.changed().await.unwrap();
    }
}

async fn contains(control: &TerminalControl, expected: &str) {
    let mut status = control.subscribe();
    loop {
        status.borrow_and_update();
        if let Some(view) = control.snapshot().await.unwrap() {
            let text: String = view.cells.iter().map(|cell| cell.text()).collect();
            if text.contains(expected) {
                return;
            }
        }
        status.changed().await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires Linux OpenSSH sshd, ssh-keygen, and a usable local account"]
async fn openssh_workspace_keeps_same_host_tabs_independent() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let fixture = OpenSsh::new().await;
        fixture.certificate("127.0.0.1", "-1h:+1h", true, &[]);
        let script = fixture.keys.path().join("workspace.sh");
        fs::write(
            &script,
            concat!(
                "stty -echo\n",
                "printf 'workspace-ready\\r\\n'\n",
                "while IFS= read -r line; do printf '<%s>\\r\\n' \"$line\"; done\n",
            ),
        )
        .unwrap();
        fixture.force_command_script(&script);
        let store = ClientStore::create(
            &fixture.keys.path().join("workspace.redb"),
            &TestDevice::default(),
        )
        .unwrap();
        let (factory, _prompts) = super::super::connection_factory(Arc::new(store));
        let mut workspace = Workspace::new(tokio::runtime::Handle::current(), Arc::new(factory));
        let first_login = fixture.login().await;
        let second_login = fixture.login().await;
        let first_peer = fixture.serve();
        let second_peer = fixture.serve();
        let first = workspace
            .open(tab(first_login, fixture.policy.clone()))
            .unwrap();
        let second = workspace
            .open(tab(second_login, fixture.policy.clone()))
            .unwrap();
        assert_ne!(first, second);
        assert_eq!(workspace.tabs().collect::<Vec<_>>(), [first, second]);
        assert_eq!(workspace.focused(), Some(second));

        let first_terminal = ready(workspace.state(first).unwrap()).await;
        let second_terminal = ready(workspace.state(second).unwrap()).await;
        contains(&first_terminal, "workspace-ready").await;
        contains(&second_terminal, "workspace-ready").await;
        let first_attempt = *workspace.connection(first).unwrap().borrow();
        let second_attempt = *workspace.connection(second).unwrap().borrow();
        assert_eq!(first_attempt.phase, ruserbox_ssh::Phase::Connected);
        assert_eq!(second_attempt.phase, ruserbox_ssh::Phase::Connected);
        assert_ne!(first_attempt.id, second_attempt.id);
        for (id, line, terminal) in [
            (first, "first", &first_terminal),
            (second, "second", &second_terminal),
        ] {
            assert!(workspace.focus(id));
            let focused = workspace.focused_terminal().unwrap();
            assert!(Arc::ptr_eq(&focused, terminal));
            focused.commit_text(line.into()).await.unwrap();
            focused
                .send_key(Key::Enter, Modifiers::default())
                .await
                .unwrap();
        }
        // Both panes continue updating, even while only the second is visible.
        contains(&first_terminal, "<first>").await;
        contains(&second_terminal, "<second>").await;

        assert!(workspace.disconnect(first));
        let mut first_status = first_terminal.subscribe();
        first_status
            .wait_for(|status| status.phase == Phase::Finished(Exit::Detached))
            .await
            .unwrap();
        assert_eq!(
            first_terminal.commit_text("late".into()).await,
            Err(InteractionError::Closed)
        );
        contains(&first_terminal, "<first>").await;
        assert_eq!(second_terminal.subscribe().borrow().phase, Phase::Connected);
        assert_eq!(workspace.tabs().count(), 2);

        assert!(workspace.close(second));
        assert_eq!(workspace.focused(), Some(first));
        let mut second_status = second_terminal.subscribe();
        second_status
            .wait_for(|status| status.phase == Phase::Finished(Exit::Detached))
            .await
            .unwrap();
        first_peer.await.unwrap();
        second_peer.await.unwrap();
    })
    .await
    .expect("workspace fixture timed out");
}

#[tokio::test]
async fn workspace_bounds_opening_attempts_and_cancels_before_network_access() {
    use crate::services::workspace::MAX_TABS;

    let store_dir = tempfile::tempdir().unwrap();
    let store = ClientStore::create(
        &store_dir.path().join("workspace.redb"),
        &TestDevice::default(),
    )
    .unwrap();
    let (factory, _prompts) = super::super::connection_factory(Arc::new(store));
    let mut workspace = Workspace::new(tokio::runtime::Handle::current(), Arc::new(factory));
    let request = || {
        tab(
            Login {
                host: HostIdentity::new("workspace-fixture", "127.0.0.1", 9).unwrap(),
                user: "fixture".into(),
                credential: Credential::Password(Zeroizing::new("fixture".into())),
            },
            ConnectionPolicy::default(),
        )
    };
    // The current-thread executor cannot start any attempt until this test yields.
    let ids: Vec<_> = (0..MAX_TABS)
        .map(|_| workspace.open(request()).unwrap())
        .collect();
    assert_eq!(workspace.open(request()), Err(WorkspaceFull));
    let mut states = ids
        .iter()
        .map(|id| workspace.state(*id).unwrap())
        .collect::<Vec<_>>();
    let connections = ids
        .iter()
        .map(|id| workspace.connection(*id).unwrap())
        .collect::<Vec<_>>();
    for id in ids {
        assert!(workspace.close(id));
    }
    assert!(workspace.focused().is_none());
    assert_eq!(workspace.open(request()), Err(WorkspaceFull));
    for (state, connection) in states.iter_mut().zip(connections) {
        state
            .wait_for(|state| matches!(state, TabState::Cancelled))
            .await
            .unwrap();
        assert_eq!(connection.borrow().phase, ruserbox_ssh::Phase::Idle);
    }
    assert!(workspace.open(request()).is_ok());
}
