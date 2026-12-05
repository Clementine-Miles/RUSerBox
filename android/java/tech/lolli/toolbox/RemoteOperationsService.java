package tech.lolli.toolbox;

import android.Manifest;
import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.pm.ServiceInfo;
import android.net.Uri;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;

/** Android lifetime and notification for one user-authorized native operation. */
public final class RemoteOperationsService extends Service {
    private static final int SSH = 1;
    private static final int TRANSFER = 2;
    @SuppressWarnings("deprecation")
    private static final int LEGACY_UNTYPED = ServiceInfo.FOREGROUND_SERVICE_TYPE_NONE;
    private static final int ACTIVE = 1;
    private static final int PERMISSION_REQUIRED = 2;
    private static final int NOTIFICATIONS_DISABLED = 3;
    private static final int NOT_VISIBLE = 4;
    private static final int START_DENIED = 5;
    private static final int USER_STOP = 6;
    private static final int TIMEOUT = 7;
    private static final int DESTROYED = 8;

    private static final int PERMISSION_REQUEST = 0x5340;
    private static final int NOTIFICATION_ID = 190;
    private static final String CHANNEL = "remote_operations";
    private static final String START = "tech.lolli.toolbox.REMOTE_OPERATION_START";
    private static final String STOP = "tech.lolli.toolbox.REMOTE_OPERATION_STOP";
    private static final String ID = "operation";
    private static final String KIND = "kind";
    private static final Handler MAIN = new Handler(Looper.getMainLooper());

    // Service state is confined to the UI thread. No Activity is retained.
    private static RemoteOperationsService current;
    private long generation;
    private int latestStartId;
    private int foregroundStartId;
    private int foregroundType;

    static void request(Activity activity, long id, int kind, boolean resumed) {
        if (!nativeLeaseExists(id)) return;
        if (!resumed || activity.isDestroyed() || activity.isFinishing()) {
            nativeEvent(id, NOT_VISIBLE);
            return;
        }
        try {
            if (activity.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
                    != PackageManager.PERMISSION_GRANTED) {
                activity.requestPermissions(
                        new String[] { Manifest.permission.POST_NOTIFICATIONS }, PERMISSION_REQUEST);
                nativeEvent(id, PERMISSION_REQUIRED);
                return;
            }
            NotificationManager manager = activity.getSystemService(NotificationManager.class);
            if (!notificationsAvailable(manager)) {
                nativeEvent(id, NOTIFICATIONS_DISABLED);
                return;
            }
            // The Activity is visible. A normal start is sufficient and lets a
            // superseded request stop without promoting a retired operation.
            Intent intent = new Intent(activity, RemoteOperationsService.class)
                    .setAction(START).putExtra(ID, id).putExtra(KIND, kind);
            if (activity.startService(intent) == null) {
                nativeEvent(id, START_DENIED);
            }
        } catch (RuntimeException error) {
            nativeEvent(id, START_DENIED);
        }
    }

    static void release(long id) {
        MAIN.post(() -> {
            RemoteOperationsService service = current;
            if (service != null && service.generation == id) {
                service.finish();
            }
        });
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        latestStartId = startId;
        long requested = intent == null ? 0 : intent.getLongExtra(ID, 0);
        String action = intent == null ? null : intent.getAction();
        if (STOP.equals(action) && generation == requested && requested != 0) {
            nativeEvent(requested, USER_STOP);
            finish();
            return START_NOT_STICKY;
        }
        int kind = intent == null ? 0 : intent.getIntExtra(KIND, 0);
        if (!START.equals(action) || (kind != SSH && kind != TRANSFER)
                || !nativeLeaseExists(requested)) {
            if (generation == 0) stopSelfResult(startId);
            return START_NOT_STICKY;
        }
        long previous = generation;
        try {
            NotificationManager manager = getSystemService(NotificationManager.class);
            if (!notificationsAvailable(manager)) {
                nativeEvent(requested, NOTIFICATIONS_DISABLED);
                finish();
                return START_NOT_STICKY;
            }
            int type = ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC;
            if (kind == SSH) {
                // Android 13 does not define specialUse; the older service
                // contract allows an untyped SSH operation started from the UI.
                type = Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE
                        ? ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
                        : LEGACY_UNTYPED;
            }
            startForeground(NOTIFICATION_ID, notification(requested, kind), type);
            if (previous != 0 && previous != requested) {
                nativeEvent(previous, DESTROYED);
            }
            current = this;
            generation = requested;
            foregroundStartId = startId;
            foregroundType = type;
            if (!nativeEvent(requested, ACTIVE)) finish();
        } catch (RuntimeException error) {
            nativeEvent(requested, START_DENIED);
            finish();
        }
        return START_NOT_STICKY;
    }

    // Android 15+ enforces a time budget for dataSync foreground services.
    @Override
    public void onTimeout(int startId, int foregroundServiceType) {
        if (generation == 0 || startId < foregroundStartId
                || foregroundServiceType != foregroundType) {
            return;
        }
        nativeEvent(generation, TIMEOUT);
        finish();
    }

    @Override
    public void onDestroy() {
        if (generation != 0) nativeEvent(generation, DESTROYED);
        generation = 0;
        if (current == this) current = null;
        super.onDestroy();
    }

    private static boolean notificationsAvailable(NotificationManager manager) {
        if (manager == null || !manager.areNotificationsEnabled()) return false;
        manager.createNotificationChannel(new NotificationChannel(
                CHANNEL, "Background remote operations", NotificationManager.IMPORTANCE_LOW));
        NotificationChannel channel = manager.getNotificationChannel(CHANNEL);
        return channel != null && channel.getImportance() != NotificationManager.IMPORTANCE_NONE;
    }

    private Notification notification(long id, int kind) {
        Intent open = Intent.makeMainActivity(new ComponentName(this, NativeClientActivity.class))
                .addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP | Intent.FLAG_ACTIVITY_SINGLE_TOP);
        PendingIntent content = PendingIntent.getActivity(this, 0, open, PendingIntent.FLAG_IMMUTABLE);
        Intent cancel = new Intent(this, RemoteOperationsService.class)
                .setAction(STOP)
                .setData(Uri.parse("ruserbox-operation://stop/" + id))
                .putExtra(ID, id);
        PendingIntent stop = PendingIntent.getService(this, 0, cancel, PendingIntent.FLAG_IMMUTABLE);
        return new Notification.Builder(this, CHANNEL)
                .setSmallIcon(android.R.drawable.stat_notify_sync)
                .setContentTitle("RUSerBox")
                .setContentText(kind == SSH ? "Background SSH session" : "Background file transfer")
                .setContentIntent(content)
                .setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE)
                .setOngoing(true)
                .setVisibility(Notification.VISIBILITY_PRIVATE)
                .addAction(new Notification.Action.Builder(null, "Stop", stop).build())
                .build();
    }

    private void finish() {
        generation = 0;
        foregroundStartId = 0;
        foregroundType = LEGACY_UNTYPED;
        if (current == this) current = null;
        stopForeground(STOP_FOREGROUND_REMOVE);
        stopSelfResult(latestStartId);
    }

    private static native boolean nativeLeaseExists(long id);
    private static native boolean nativeEvent(long id, int event);
}
