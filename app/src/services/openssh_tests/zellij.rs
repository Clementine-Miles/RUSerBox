use std::future::Future;
use std::os::unix::fs::DirBuilderExt;

use ruserbox_terminal::{Key, Modifiers};
use sbm_parser::script::shell_quote_unix as quote;

use super::*;
use crate::services::{
    terminal::{Exit, Phase, TerminalControl},
    workspace::{OpenTab, Program, Workspace, ZellijMode},
    zellij::Zellij,
};

const NAME: &str = "v10 fixture's session";
const PROOF: &str = "ruserbox-reattach-proof";

struct RemoteZellij {
    binary: PathBuf,
    environment: Vec<(&'static str, PathBuf)>,
}

impl RemoteZellij {
    fn prepare(host: &OpenSsh) -> Self {
        let dir = host.keys.path();
        let binary = PathBuf::from(
            std::env::var_os("RUSERBOX_ZELLIJ")
                .expect("set RUSERBOX_ZELLIJ to the Zellij executable"),
        )
        .canonicalize()
        .unwrap();
        assert_eq!(binary.file_name().unwrap(), "zellij");
        let environment: Vec<_> = [
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_RUNTIME_DIR", "runtime"),
            ("ZELLIJ_SOCKET_DIR", "socket"),
            ("ZELLIJ_CONFIG_DIR", "zellij-config"),
        ]
        .into_iter()
        .map(|(name, subdir)| {
            let path = dir.join(subdir);
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            (name, path)
        })
        .collect();
        fs::write(
            dir.join("zellij-config/config.kdl"),
            concat!(
                "default_shell \"/bin/sh\"\n",
                "session_serialization false\n",
                "show_startup_tips false\n",
                "show_release_notes false\n",
                "mouse_mode false\n",
            ),
        )
        .unwrap();
        let script = dir.join("remote-zellij.sh");
        let mut launcher = String::new();
        for (name, path) in &environment {
            use std::fmt::Write;
            writeln!(launcher, "export {name}={}", quote(path.to_str().unwrap())).unwrap();
        }
        launcher.push_str(&format!(
            "export PATH={}:\"$PATH\"\nexec /bin/sh -c \"$SSH_ORIGINAL_COMMAND\"\n",
            quote(binary.parent().unwrap().to_str().unwrap())
        ));
        fs::write(&script, launcher).unwrap();
        host.force_command_script(&script);
        Self {
            binary,
            environment,
        }
    }
}

impl Drop for RemoteZellij {
    fn drop(&mut self) {
        // Leave other processes and the user's regular Zellij namespace alone.
        let _ = Command::new(&self.binary)
            .args(["kill-session", NAME])
            .envs(self.environment.iter().map(|(key, value)| (key, value)))
            .output();
    }
}

async fn deadline<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(15), future)
        .await
        .expect("remote fixture deadline elapsed")
}

async fn expect_text(control: &TerminalControl, text: &str) {
    let mut status = control.subscribe();
    deadline(async {
        loop {
            let view = control.snapshot().await.unwrap();
            let phase = status.borrow().phase;
            if let Some(view) = view {
                let lines: Vec<_> = view
                    .cells
                    .chunks_exact(view.dimensions.columns())
                    .map(|row| row.iter().map(|cell| cell.text()).collect::<String>())
                    .collect();
                assert_eq!(phase, Phase::Connected, "remote screen: {lines:#?}");
                if lines.iter().any(|line| line.contains(text)) {
                    return;
                }
            }
            status.changed().await.expect("remote terminal exited");
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "requires Linux OpenSSH and RUSERBOX_ZELLIJ pointing to a Zellij executable"]
async fn zellij_keeps_live_pane_across_verified_ssh_reconnects() {
    let f = OpenSsh::new().await;
    f.certificate("127.0.0.1", "-1h:+1h", true, &[]);
    let zellij = RemoteZellij::prepare(&f);
    let store = Arc::new(
        ClientStore::create(&f.keys.path().join("client.redb"), &TestDevice::default()).unwrap(),
    );
    let (factory, prompts) = super::super::connection_factory(store);
    drop(prompts);
    let factory = Arc::new(factory);
    let remote = Zellij::new(&factory, &f.policy);
    let mut workspace = Workspace::new(tokio::runtime::Handle::current(), factory.clone());
    let management = SessionSlot::default();

    let peer = f.serve();
    let binary = remote
        .discover(&management, f.login().await, ConnectionRoute::default())
        .await
        .unwrap()
        .expect("Zellij discovered through remote PATH");
    assert_eq!(binary.path(), zellij.binary.to_str().unwrap());
    deadline(peer).await.unwrap();

    let list = || async {
        let peer = f.serve();
        let names = remote
            .list(
                &management,
                f.login().await,
                ConnectionRoute::default(),
                &binary,
            )
            .await
            .unwrap();
        deadline(peer).await.unwrap();
        names
    };
    assert!(list().await.is_empty());

    let cwd = f.keys.path().join("pane's directory");
    fs::create_dir(&cwd).unwrap();
    let request = |login, name: &str, mode| OpenTab {
        login,
        route: ConnectionRoute::default(),
        policy: f.policy.clone(),
        terminal_type: "vt100".into(),
        size: PtySize {
            columns: 100,
            rows: 28,
            pixel_width: 0,
            pixel_height: 0,
        },
        program: Program::Zellij {
            binary: binary.clone(),
            name: name.into(),
            mode,
        },
    };
    let peer = f.serve();
    let first = workspace
        .open(request(
            f.login().await,
            NAME,
            ZellijMode::CreateIfAbsent {
                working_directory: Some(cwd.to_str().unwrap().into()),
            },
        ))
        .unwrap();
    let control = deadline(workspace::ready(workspace.state(first).unwrap())).await;
    expect_text(&control, "Ctrl").await;
    control
        .commit_text("printf 'ruserbox-%s' 'reattach-proof'; pwd".into())
        .await
        .unwrap();
    control
        .send_key(Key::Enter, Modifiers::default())
        .await
        .unwrap();
    expect_text(&control, PROOF).await;
    expect_text(&control, cwd.to_str().unwrap()).await;
    assert!(workspace.close(first));
    deadline(
        control
            .subscribe()
            .wait_for(|status| status.phase == Phase::Finished(Exit::Detached)),
    )
    .await
    .unwrap();
    deadline(peer).await.unwrap();
    assert_eq!(list().await, [NAME]);

    let peer = f.serve();
    let missing = workspace
        .open(request(
            f.login().await,
            "v10 fixture",
            ZellijMode::Existing,
        ))
        .unwrap();
    let control = deadline(workspace::ready(workspace.state(missing).unwrap())).await;
    deadline(
        control
            .subscribe()
            .wait_for(|status| status.phase == Phase::Finished(Exit::Remote(Some(1)))),
    )
    .await
    .unwrap();
    assert!(workspace.close(missing));
    deadline(peer).await.unwrap();

    let peer = f.serve();
    let attached = workspace
        .open(request(f.login().await, NAME, ZellijMode::Existing))
        .unwrap();
    let control = deadline(workspace::ready(workspace.state(attached).unwrap())).await;
    expect_text(&control, PROOF).await;
    // The reattached pane, Zellij's frame and status bar included, through
    // the production glyph and terminal renderer (needs an X11 display).
    #[cfg(feature = "sdf-validation")]
    if std::env::var_os("DISPLAY").is_some() {
        let grid = control
            .snapshot()
            .await
            .unwrap()
            .expect("live pane snapshot");
        let ink = tokio::task::spawn_blocking(move || {
            crate::graphics::validation::render_snapshot_ink(grid)
        })
        .await
        .unwrap();
        assert!(
            ink > 200,
            "Zellij output left the frame nearly blank ({ink})"
        );
    }

    let manager = f.serve();
    remote
        .terminate(
            &management,
            f.login().await,
            ConnectionRoute::default(),
            &binary,
            NAME,
        )
        .await
        .unwrap();
    deadline(manager).await.unwrap();
    deadline(
        control
            .subscribe()
            .wait_for(|status| matches!(status.phase, Phase::Finished(Exit::Remote(_)))),
    )
    .await
    .unwrap();
    deadline(peer).await.unwrap();
    assert!(list().await.is_empty());
}
