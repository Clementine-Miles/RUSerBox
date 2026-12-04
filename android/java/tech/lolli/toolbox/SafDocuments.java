package tech.lolli.toolbox;

import android.app.Activity;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.CancellationSignal;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;
import java.io.IOException;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.SynchronousQueue;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;

/** Framework document picker and URI-to-descriptor handoff. State belongs to the main thread. */
final class SafDocuments {
    private static final int FIRST_DOCUMENT_REQUEST = 0x5341;
    private static final int DOCUMENT_REQUEST_LIMIT = 0x10000;
    private static final int OK = 0;
    private static final int CANCELLED = 1;
    private static final int CLOSED = 2;
    private static final int DENIED = 3;
    private static final int BUSY = 4;
    private static final int UNAVAILABLE = 5;
    private static final ThreadPoolExecutor OPENER = new ThreadPoolExecutor(
            0, 1, 30, TimeUnit.SECONDS, new SynchronousQueue<>(),
            operation -> new Thread(operation, "RUSerBox document opener"));
    // Main-thread only. A recreated Activity can receive a prior picker's result.
    private static int nextDocumentRequest = FIRST_DOCUMENT_REQUEST;

    private final Activity activity;
    private Request active;
    private boolean destroyed;

    private static final class Request {
        final long id;
        final int code;
        final boolean write;
        final boolean named;
        final CancellationSignal signal = new CancellationSignal();
        boolean waitingForPicker = true;
        boolean cancelled;

        Request(long id, int code, boolean write, boolean named) {
            this.id = id;
            this.code = code;
            this.write = write;
            this.named = named;
        }
    }

    SafDocuments(Activity activity) {
        this.activity = activity;
    }

    void request(long id, String mimeType, String filename, boolean named) {
        activity.runOnUiThread(() -> {
            if (destroyed || activity.isFinishing()) {
                deliver(id, CLOSED, -1, null);
                return;
            }
            if (active != null) {
                deliver(id, BUSY, -1, null);
                return;
            }
            if (nextDocumentRequest >= DOCUMENT_REQUEST_LIMIT) {
                deliver(id, UNAVAILABLE, -1, null);
                return;
            }
            Request request = new Request(id, nextDocumentRequest++, !filename.isEmpty(), named);
            active = request;
            Intent intent = new Intent(request.write
                    ? Intent.ACTION_CREATE_DOCUMENT : Intent.ACTION_OPEN_DOCUMENT);
            intent.addCategory(Intent.CATEGORY_OPENABLE);
            intent.setType(mimeType);
            if (request.write) {
                intent.putExtra(Intent.EXTRA_TITLE, filename);
            }
            try {
                activity.startActivityForResult(intent, request.code);
            } catch (SecurityException error) {
                finish(request, DENIED, null);
            } catch (RuntimeException error) {
                finish(request, UNAVAILABLE, null);
            }
        });
    }

    void cancel(long id) {
        activity.runOnUiThread(() -> {
            if (active == null || active.id != id) {
                return;
            }
            active.cancelled = true;
            if (active.waitingForPicker) {
                // Keep the request code occupied until the framework delivers its result.
                activity.finishActivity(active.code);
            } else {
                active.signal.cancel();
            }
        });
    }

    void destroy() {
        destroyed = true;
        if (active != null) {
            Request request = active;
            active = null;
            deliver(request.id, CLOSED, -1, null);
            request.signal.cancel();
        }
    }

    boolean activityResult(int code, int result, Intent data) {
        if (code < FIRST_DOCUMENT_REQUEST || code >= nextDocumentRequest) {
            return false;
        }
        Request request = active;
        if (request == null || request.code != code || !request.waitingForPicker) {
            return true;
        }
        request.waitingForPicker = false;
        if (request.cancelled || result != Activity.RESULT_OK) {
            finish(request, CANCELLED, null);
            return true;
        }
        Uri uri = data == null ? null : data.getData();
        if (uri == null || !"content".equals(uri.getScheme()) || uri.getAuthority() == null) {
            finish(request, DENIED, null);
            return true;
        }
        // The provider may be slow. A blocked open occupies the only process-wide slot.
        try {
            OPENER.execute(() -> open(request, uri));
        } catch (RejectedExecutionException error) {
            finish(request, BUSY, null);
        }
        return true;
    }

    private void open(Request request, Uri uri) {
        try {
            char[] name = request.named ? displayName(request, uri) : null;
            ParcelFileDescriptor fd = activity.getContentResolver().openFileDescriptor(
                    uri, request.write ? "wt" : "r", request.signal);
            activity.runOnUiThread(() -> finish(request, OK, fd, name));
        } catch (SecurityException error) {
            activity.runOnUiThread(() -> finish(request, DENIED, null));
        } catch (IOException | RuntimeException error) {
            activity.runOnUiThread(() -> finish(request, UNAVAILABLE, null));
        }
    }

    private char[] displayName(Request request, Uri uri) {
        try (Cursor rows = activity.getContentResolver().query(uri,
                new String[] { OpenableColumns.DISPLAY_NAME }, null, null, null, request.signal)) {
            if (rows == null || !rows.moveToFirst()) {
                return null;
            }
            int column = rows.getColumnIndex(OpenableColumns.DISPLAY_NAME);
            String name = column >= 0 ? rows.getString(column) : null;
            return name != null && name.length() <= 255 ? name.toCharArray() : null;
        }
    }

    private void finish(Request request, int status, ParcelFileDescriptor descriptor) {
        finish(request, status, descriptor, null);
    }

    private void finish(Request request, int status, ParcelFileDescriptor descriptor, char[] name) {
        try (ParcelFileDescriptor fd = descriptor) {
            if (active != request) {
                return;
            }
            active = null;
            if (request.cancelled) {
                deliver(request.id, CANCELLED, -1, null);
            } else if (fd == null) {
                deliver(request.id, status == OK ? UNAVAILABLE : status, -1, null);
            } else {
                int raw;
                try {
                    raw = fd.detachFd();
                } catch (IllegalStateException error) {
                    deliver(request.id, UNAVAILABLE, -1, null);
                    return;
                }
                deliver(request.id, OK, raw, name);
            }
        } catch (IOException ignored) {
            // A stale descriptor can already have been disconnected by the provider.
        }
    }

    private static native void deliver(long id, int status, int fd, char[] name);
}
