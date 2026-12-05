use std::os::unix::{
    ffi::OsStrExt,
    fs::{MetadataExt, PermissionsExt},
};

use super::*;

#[tokio::test]
#[ignore = "requires Linux OpenSSH sshd, ssh-keygen, and a usable local account"]
async fn openssh_sftp_replace_unchanged_keeps_metadata_and_refuses_changed_files() {
    let f = OpenSsh::new().await;
    f.certificate("127.0.0.1", "-1h:+1h", true, &[]);
    f.enable_sftp();
    let directory = f.keys.path().join("replace-fixture");
    fs::create_dir(&directory).unwrap();
    let path = directory.join("config.txt");
    fs::write(&path, b"version one\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    // Root can hand the file to another owner; the replacement must keep it.
    let foreign = running_as_root().then_some((4242, 4343));
    if let Some((uid, gid)) = foreign {
        std::os::unix::fs::chown(&path, Some(uid), Some(gid)).unwrap();
    }
    let link = directory.join("link.txt");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    let target = path.as_os_str().as_bytes();

    let store = Arc::new(
        ClientStore::create(&f.keys.path().join("client.redb"), &TestDevice::default()).unwrap(),
    );
    let (factory, prompts) = super::super::connection_factory(store);
    drop(prompts);
    let slot = SessionSlot::default();
    let login = f.login().await;
    let sshd = f.serve();
    let mut session = factory
        .open_sftp(&slot, login, ConnectionRoute::default(), &f.policy)
        .await
        .unwrap();
    assert!(session.supports_upload(UploadMode::Replace));
    let cancel = CancellationToken::new();
    let options = |stamp| UploadOptions {
        mode: UploadMode::ReplaceUnchanged(stamp),
        max_bytes: 1024,
        cancel: &cancel,
    };

    assert_eq!(
        session.stamp(link.as_os_str().as_bytes()).await,
        Err(SftpError::NotRegular)
    );
    assert_eq!(
        session.stamp(directory.as_os_str().as_bytes()).await,
        Err(SftpError::NotRegular)
    );
    let bare = session.stamp(target).await.unwrap();
    assert_eq!(bare.sha256, None);
    let (content, original) = session.read_stamped(target, 1024, &cancel).await.unwrap();
    assert_eq!(content, b"version one\n");
    assert_eq!(
        original,
        RemoteStamp {
            sha256: original.sha256,
            ..bare
        }
    );
    assert!(original.sha256.is_some());
    assert_eq!(original.size, 12);
    assert_eq!(original.permissions(), 0o640);

    // The original is replaced, keeping its mode, owner and group.
    let receipt = session
        .upload(
            target,
            &mut b"version two\n".as_slice(),
            options(original),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(receipt.bytes, 12);
    assert!(receipt.remaining_staging.is_none());
    assert_eq!(fs::read(&path).unwrap(), b"version two\n");
    let metadata = fs::symlink_metadata(&path).unwrap();
    assert_eq!(metadata.mode() & 0o7777, 0o640);
    assert_eq!(
        (metadata.uid(), metadata.gid()),
        (original.uid, original.gid)
    );
    if let Some((uid, gid)) = foreign {
        assert_eq!((metadata.uid(), metadata.gid()), (uid, gid));
    }
    assert!(fs::read_link(&link).is_ok(), "the symlink is left alone");

    // The stamp from before the first replacement is now stale, even though
    // size, mode, owner and (within one second) mtime can all be unchanged.
    let error = session
        .upload(
            target,
            &mut b"stale\n".as_slice(),
            options(original),
            |_| {},
        )
        .await
        .unwrap_err();
    assert_eq!(error.cause, SftpError::Changed);
    assert!(!error.publication_uncertain && error.remaining_staging.is_none());
    assert_eq!(fs::read(&path).unwrap(), b"version two\n");

    // Another writer while the replacement is staged is detected before publication.
    let (_, current) = session.read_stamped(target, 1024, &cancel).await.unwrap();
    let error = session
        .upload(
            target,
            &mut b"edited on the device\n".as_slice(),
            options(current),
            // Same length as the stamped content: only the digest differs.
            |_| fs::write(&path, b"version 2!!\n").unwrap(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.cause, SftpError::Changed);
    assert!(error.remaining_staging.is_none());
    assert_eq!(fs::read(&path).unwrap(), b"version 2!!\n");

    // A file replaced by a symlink is not followed.
    let current = session.stamp(target).await.unwrap();
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(directory.join("elsewhere"), &path).unwrap();
    let error = session
        .upload(target, &mut b"nope\n".as_slice(), options(current), |_| {})
        .await
        .unwrap_err();
    assert_eq!(error.cause, SftpError::Changed);
    assert!(
        fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    // Only the fixture entries remain: no staging files.
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 2);

    session.disconnect().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), sshd)
        .await
        .unwrap()
        .unwrap();
}

fn running_as_root() -> bool {
    fs::metadata("/proc/self").is_ok_and(|metadata| metadata.uid() == 0)
}
