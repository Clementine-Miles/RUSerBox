# Android integration in the Flutter client

## Background sessions

`TermSessionManager` owns the foreground service policy. Keep it running while a session or transfer is active, or while the app is backgrounded with `bgRun` enabled. The session payload carries `keepAlive` so an empty session list can preserve the notification. Background mode requires notification permission.

On Android 12+, `MainActivity.onPause` starts the configured keep-alive before `onStop`. Flutter's `paused` event arrives too late. `activityPaused` and `activityResumed` drive `setBackgrounded` without reacting to notification-shade focus changes. The Quick Settings tile reads `ForegroundService.sessionCount` and uses Stop All, with `unlockAndRun` on the lock screen.

## Android UI and incoming files

`AndroidSystemSync` updates launcher shortcuts, keyboard shortcut listings, transfer notifications and per-app language. Removed hosts disable their pinned shortcuts. Transfer notifications use Android 16's `ProgressStyle` and promoted ongoing presentation, with a progress bar on earlier versions. Keep `locales_config.xml` in sync with the ARBs. The app pushes its locale at startup and reads Android's setting on resume.

`IncomingActivity` receives shares and `PROCESS_TEXT` in a separate task, then brings the app forward with an empty intent. `DropListener` copies drops only over a Dart `DropZones` target while it holds the URI grant. `IncomingFiles` accepts external `content://` URIs, copies into `cache/incoming/<batch>/` and passes the copy through `IncomingInbox`. Transfer completion removes the batch and `purgeStale` sweeps batches after a day. Shared text opens as a snippet draft.

## PRoot and local files

The build hook packages `libproot.so` and `libproot-loader.so` under `lib/arm64-v8a`. `packages/fl_tty/scripts/build-proot-android.sh` also builds them with GNU awk. Keep `jniLibs.useLegacyPackaging = true` so the extracted files can be executed.

The aarch64 rootfs installer verifies the signed manifest and archives, confines extraction to the guest root and installs atomically. It runs without root privileges. Local processes end with the app process. Remote Zellij sessions remain on the host for reattachment.

Use `Files.walkFileTree` with default options to remove fixture trees that contain symlinks. `File.deleteRecursively()` can follow links out of the fixture. The Linux DocumentsProvider's `deleteTree` checks `lstat` before descending.

## Packaging

Keep bytecode at Java 17 with core library desugaring. `android.builtInKotlin=false` and `android.newDsl=false` remain until the Flutter Gradle plugin and its dependencies support AGP 9's Kotlin integration and DSL. [Flutter issue 181383](https://github.com/flutter/flutter/issues/181383)

Use the arm64 release build and verifier documented in the build guide. The reproducibility workflow runs via `workflow_dispatch` and compares unsigned F-Droid APKs built from two paths using the same toolchain and source epoch. It checks path leakage and nondeterministic output under those conditions. [Building](BUILDING.md) · [Workflow](../.github/workflows/android-reproducible.yml)
