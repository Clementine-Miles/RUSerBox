part of '../backup.dart';

/// Whether the backup syncs to WebDAV automatically.
enum _SyncDest {
  off,
  webdav;

  static _SyncDest get current => PrefProps.webdavSync.get() ? webdav : off;

  String get name => switch (this) {
    off => l10n.syncOff,
    webdav => 'WebDAV',
  };

  IconData get icon => switch (this) {
    off => Icons.sync_disabled,
    webdav => Icons.storage,
  };

  /// The configured WebDAV host.
  String? get note => switch (this) {
    off => null,
    webdav => switch (SyncRemotes.webdavUrl) {
      final url? => Uri.tryParse(url)?.host ?? url,
      null => null,
    },
  };
}

/// The sync group: where it goes and how that went, what it carries, and the
/// one-off copies to a file or the clipboard.
extension _SyncWidgets on _BackupPageState {
  /// Beside each other where the pane has room for two columns.
  Widget get _buildSyncSection {
    return LayoutBuilder(
      builder: (context, box) {
        final pad = context.padBottom(UIs.roundRectCardPadding);
        if (box.maxWidth < _twoColumns) {
          return ListView(padding: pad, children: _syncTiles);
        }
        return SingleChildScrollView(
          padding: pad,
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Expanded(child: Column(children: _syncAutoTiles)),
              Expanded(child: Column(children: _syncOtherTiles)),
            ],
          ),
        );
      },
    );
  }

  static const _twoColumns = 720.0;

  List<Widget> get _syncTiles => [..._syncAutoTiles, ..._syncOtherTiles];

  List<Widget> get _syncAutoTiles => [
    CenterGreyTitle(l10n.syncAuto),
    ListenableBuilder(
      listenable: _destChanges,
      builder: (context, _) {
        final dest = _SyncDest.current;
        return Column(
          children: [
            _buildDestPicker(dest),
            if (dest == _SyncDest.webdav) _buildWebdavDetails(),
          ],
        );
      },
    ),
  ];

  List<Widget> get _syncOtherTiles => [
    CenterGreyTitle(libL10n.content),
    CardX(
      child: Column(
        children: [
          _buildBakPwd,
          _buildSyncedData,
        ],
      ),
    ),
    CenterGreyTitle(libL10n.manual),
    ListenableBuilder(
      listenable: Listenable.merge([_destChanges, remoteLoading]),
      builder: (context, _) => _buildManual(_SyncDest.current),
    ),
  ];

  /// One-time copies to or from a file, the clipboard, or WebDAV.
  Widget _buildManual(_SyncDest channel) {
    return CardX(
      child: Column(
        children: [
          _manualRow(
            Icons.insert_drive_file_outlined,
            libL10n.file,
            onRestore: () => BackupService.restore(context, FileBackupSource()),
            action: libL10n.export,
            onAction: () => BackupService.backup(context, FileBackupSource()),
          ),
          ListTile(
            leading: const Icon(Icons.lock_outline),
            title: Text(l10n.exportMigrationDatabase),
            trailing: _exportingDatabase
                ? const SizedBox.square(
                    dimension: 20,
                    child: CircularProgressIndicator(strokeWidth: 2),
                  )
                : null,
            onTap: _exportingDatabase ? null : _exportMigrationDatabase,
          ),
          _manualRow(
            Icons.content_paste,
            libL10n.clipboard,
            onRestore: () => BackupService.restore(context, ClipboardBackupSource()),
            action: libL10n.copy,
            onAction: () => BackupService.backup(context, ClipboardBackupSource()),
          ),
          if (_webdavSet && channel != _SyncDest.webdav)
            _manualRow(
              _SyncDest.webdav.icon,
              _SyncDest.webdav.name,
              busy: remoteLoading.value,
              onRestore: () => _onTapWebdavDl(context),
              action: libL10n.backup,
              onAction: () => _onTapWebdavUp(context),
            ),
        ],
      ),
    );
  }

  Widget _buildDestPicker(_SyncDest dest) {
    final primary = Theme.of(context).colorScheme.primary;
    return CardX(
      child: Builder(
        builder: (tile) => ListTile(
          leading: Icon(dest.icon, color: primary),
          title: Text(l10n.syncChannel),
          trailing: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Text(dest.name, style: UIs.textGrey),
              const Icon(Icons.expand_more),
            ],
          ),
          onTap: () => showContextMenu(
            tile,
            [
              for (final d in _SyncDest.values)
                ContextMenuAction(
                  text: d.name,
                  icon: d.icon,
                  note: d.note,
                  checked: d == dest,
                  onTap: () => _selectDest(d),
                ),
            ],
            at: contextMenuAnchorBelow(tile),
          ),
        ),
      ),
    );
  }

  Widget _buildWebdavDetails() {
    return CardX(
      child: Column(
        children: [
          _buildSyncStatus(),
          ListTile(
            title: Text(libL10n.server),
            subtitle: Text(
              [SyncRemotes.webdavUrl, SyncRemotes.webdavUser].nonNulls.join(' · '),
              style: UIs.textGrey,
            ),
            trailing: const Icon(Icons.chevron_right),
            onTap: () => _onTapWebdavSetting(context),
          ),
          Padding(
            padding: const EdgeInsets.fromLTRB(13, 0, 13, 7),
            child: remoteLoading.listenVal((busy) {
              if (busy) return const Align(alignment: Alignment.centerRight, child: SizedLoading.small);
              return Row(
                mainAxisAlignment: MainAxisAlignment.end,
                children: [
                  TextButton(onPressed: () => _onTapWebdavDl(context), child: Text(libL10n.restore)),
                  UIs.width7,
                  FilledButton.tonal(
                    onPressed: () => _onTapWebdavUp(context),
                    child: Text(libL10n.backup),
                  ),
                ],
              );
            }),
          ),
        ],
      ),
    );
  }

  /// How the last sync went, and when; the one thing to do about it where
  /// there is one (the password).
  Widget _buildSyncStatus() {
    return ListenableBuilder(
      listenable: Listenable.merge([
        _syncing,
        bakSync.running,
        bakSync.lastFailure,
        SyncKeyring.passwordMismatch,
        BakSyncer.remoteTooNew,
        fileLog.tooNew,
      ]),
      builder: (context, _) {
        final scheme = Theme.of(context).colorScheme;
        final failure = bakSync.lastFailure.value;
        final at = bakSync.syncCheckpoint?.$3;
        final last = at == null ? null : l10n.syncLastAt(DateTime.fromMillisecondsSinceEpoch(at).ymdhms());
        // A word for the state; what it is about, or when it last went
        // well, under it.
        final (icon, color, title, detail, onTap) = switch (()) {
          // The last one's outcome is cleared as one starts: none to say
          // until it ends.
          _ when _syncing.value || bakSync.running.value => (
            Icons.sync,
            scheme.primary,
            l10n.syncStateRunning,
            last,
            null,
          ),
          _ when SyncKeyring.passwordMismatch.value.isNotEmpty => (
            Icons.key_off,
            scheme.error,
            l10n.syncStatePassword,
            l10n.syncPasswordMismatch,
            () => _onTapSetBakPwd(context),
          ),
          _ when SchemaVersion.readsAhead || BakSyncer.remoteTooNew.value != null || fileLog.tooNew.value => (
            Icons.system_update,
            Colors.orange,
            l10n.syncStateUpdate,
            l10n.syncRemoteTooNew,
            null,
          ),
          _ when failure != null => (
            Icons.warning_rounded,
            Colors.orange,
            l10n.syncStateFailed,
            syncFailureText(failure) ?? '$failure',
            null,
          ),
          _ when last != null => (Icons.check_circle, Colors.green, l10n.syncDone, last, null),
          // Nothing synced yet, nor failed.
          _ => (Icons.sync, scheme.onSurfaceVariant, l10n.syncNow, null, _syncNow),
        };
        return ListTile(
          leading: Icon(icon, color: color),
          title: Text(title),
          subtitle: detail == null ? null : Text(detail, style: UIs.textGrey),
          onTap: onTap,
          trailing: _syncing.value || bakSync.running.value
              ? SizedLoading.small
              : IconButton(onPressed: _syncNow, icon: const Icon(Icons.sync), tooltip: l10n.syncNow),
        );
      },
    );
  }

  /// What the sync carries, switched in a sheet.
  Widget get _buildSyncedData {
    return ListTile(
      leading: const Icon(Icons.tune),
      title: Text(l10n.syncedData),
      trailing: const Icon(Icons.chevron_right),
      onTap: () => showRowsSheet<void>(
        context,
        rows: (_) => [
          for (final c in SyncCategory.values)
            if (c == SyncCategory.passphrases)
              Stores.setting.rememberKeyPassphrase.listenable().listenVal(
                (remember) => remember ? _syncCategoryTile(c) : UIs.placeholder,
              )
            else
              _syncCategoryTile(c),
        ],
      ),
    );
  }

  (IconData, String) _category(SyncCategory c) => switch (c) {
    SyncCategory.settings => (Icons.settings, libL10n.setting),
    SyncCategory.secrets => (Icons.password, l10n.syncSecrets),
    SyncCategory.passphrases => (Icons.key, l10n.keyPassphrases),
    SyncCategory.benchmarks => (Icons.speed, l10n.benchmark),
  };

  Widget _syncCategoryTile(SyncCategory c) {
    final (icon, label) = _category(c);
    return ListTile(
      leading: Icon(icon),
      title: Text(label),
      trailing: StoreSwitch(prop: c.pref),
    );
  }

  Widget _manualRow(
    IconData icon,
    String title, {
    required VoidCallback onRestore,
    required String action,
    required VoidCallback onAction,
    bool busy = false,
  }) {
    return ListTile(
      leading: Icon(icon),
      title: Text(title),
      trailing: busy
          ? SizedLoading.small
          : Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                TextButton(onPressed: onRestore, child: Text(libL10n.restore)),
                TextButton(onPressed: onAction, child: Text(action)),
              ],
            ),
    );
  }
}

extension _SyncActions on _BackupPageState {
  /// Enable automatic sync only after WebDAV has synced successfully.
  Future<void> _selectDest(_SyncDest to) async {
    if (_selectingDest || to == _SyncDest.current) return;
    _selectingDest = true;
    try {
      final enabled = to == _SyncDest.webdav;
      if (enabled && !await _enableWebdav()) return;
      // The page may close while the first sync is in progress.
      await PrefProps.webdavSync.set(enabled);
    } finally {
      _selectingDest = false;
    }
  }

  Future<bool> _enableWebdav() async {
    if (!await _ensureBakPwd(context)) return false;
    if (!mounted) return false;
    if (!_webdavSet) {
      await _onTapWebdavSetting(context);
      if (!mounted) return false;
    }
    if (!_webdavSet) {
      Toast.show(l10n.webdavSettingEmpty);
      return false;
    }
    remoteLoading.value = true;
    try {
      await bakSync.sync(rs: SyncRemotes.webdav, throttleMilli: 0);
    } finally {
      if (mounted) remoteLoading.value = false;
    }
    return _syncWent();
  }

  bool get _webdavSet =>
      SyncRemotes.webdavUrl != null && SyncRemotes.webdavUser != null && SyncRemotes.webdavPwd != null;

  /// The backup and the log, now; what went wrong is the status line's.
  Future<void> _syncNow() async {
    if (_syncing.value) return;
    _syncing.value = true;
    try {
      await bakSync.sync(throttleMilli: 0);
      await fileLog.sync();
    } catch (e, s) {
      Loggers.app.warning('Sync now', e, s);
    } finally {
      if (mounted) _syncing.value = false;
    }
  }
}
