import 'dart:io';

import 'package:fl_lib/fl_lib.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:server_box/core/extension/context/locale.dart' as app_locale;
import 'package:server_box/data/store/stores.dart';
import 'package:server_box/generated/l10n/l10n.dart';
import 'package:server_box/generated/l10n/l10n_en.dart';
import 'package:server_box/view/page/backup.dart';
import 'package:shared_preferences/shared_preferences.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  setUpAll(() {
    Paths.doc = Directory.systemTemp.createTempSync('sbm-backup-mismatch-').path;
  });
  tearDownAll(() => Directory(Paths.doc).deleteSync(recursive: true));

  setUp(() async {
    SharedPreferences.setMockInitialValues({});
    await PrefStore.shared.init();
    FlutterSecureStorage.setMockInitialValues({});
    SqliteDb.openInMemory();
    await Stores.init();
  });

  tearDown(() async {
    SyncKeyring.resetForTest();
    SyncKeyring.init(label: 'ServerBox sync key');
    await getIt.reset();
    await SqliteDb.close();
  });

  Future<void> pumpPage(WidgetTester tester) async {
    tester.view.physicalSize = const Size(800, 2400);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(
      ProviderScope(
        child: MaterialApp(
          locale: const Locale('en'),
          localizationsDelegates: const [...app_locale.appLocalizationsDelegates],
          supportedLocales: AppLocalizations.supportedLocales,
          builder: ResponsivePoints.builder,
          home: Builder(
            builder: (context) {
              app_locale.l10n = AppLocalizations.of(context)!;
              context.setLibL10n();
              return const BackupPage(section: BackupSection.sync);
            },
          ),
        ),
      ),
    );
    await tester.pump(const Duration(milliseconds: 300));
  }

  testWidgets('cancelling a migration export returns to Backup without sharing', (tester) async {
    await pumpPage(tester);
    final action = find.text(AppLocalizationsEn().exportMigrationDatabase);
    await tester.ensureVisible(action);
    await tester.tap(action);
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 400));
    final edit = find.byType(EditableText);
    expect(tester.widget<EditableText>(edit).obscureText, isTrue);
    Navigator.of(tester.element(edit)).pop();
    await tester.pumpAndSettle();
    expect(find.text(libL10n.fail), findsNothing);
    expect(tester.widget<ListTile>(find.ancestor(of: action, matching: find.byType(ListTile))).onTap, isNotNull);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('cancelling the password prompt leaves WebDAV sync off', (tester) async {
    final prefs = await SharedPreferences.getInstance();
    await prefs.setBool('lkc_sync', true);
    addTearDown(() => prefs.remove('lkc_sync'));
    await pumpPage(tester);

    final strings = AppLocalizationsEn();
    expect(find.text(strings.syncOff), findsOneWidget);
    await tester.tap(find.text(strings.syncChannel));
    await tester.pumpAndSettle();
    await tester.tap(find.text('WebDAV'));
    await tester.pumpAndSettle();
    expect(find.text(strings.remoteBackupPasswordRequired), findsOneWidget);
    await tester.tap(find.text(libL10n.cancel));
    await tester.pumpAndSettle();

    expect(PrefProps.webdavSync.get(), isFalse);
    expect(find.text(strings.syncOff), findsOneWidget);
    expect(prefs.getBool('lkc_sync'), isTrue);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets("a password the remote's key does not open is said, and goes when it does", (tester) async {
    await pumpPage(tester);
    final said = find.text(AppLocalizationsEn().syncPasswordMismatch);
    expect(said, findsNothing);

    // Said where the sync's status is: with a destination on.
    await PrefProps.webdavSync.set(true);
    addTearDown(() => PrefProps.webdavSync.set(false));
    SyncKeyring.passwordMismatch.value = {'webdav:x'};
    await tester.pump();
    expect(said, findsOneWidget);

    SyncKeyring.release('webdav:x');
    await tester.pump();
    expect(said, findsNothing);
    await tester.pumpWidget(const SizedBox.shrink());
  });
}
