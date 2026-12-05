package tech.lolli.toolbox;

import android.app.NativeActivity;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Intent;
import android.os.Bundle;
import android.util.Log;
import android.view.ViewGroup;
import android.view.WindowManager;
import java.util.Arrays;

/** Android framework callbacks for the native client. */
public final class NativeClientActivity extends NativeActivity {
    private final SafDocuments documents = new SafDocuments(this);
    private final AppLockPrompt appLockPrompt = new AppLockPrompt(this);
    private final NativeSystemUi systemUi = new NativeSystemUi(this);
    private final NativeAccessibility accessibility = new NativeAccessibility(this);
    private NativeInput input;
    private boolean resumed;

    @Override
    protected void onCreate(Bundle state) {
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_SECURE);
        super.onCreate(state);
        input = new NativeInput(this);
        getWindow().addContentView(input, new ViewGroup.LayoutParams(1, 1));
        accessibility.attach();
    }

    public void bindNativeAccessibility(long id) {
        accessibility.bind(id);
    }

    public void publishNativeAccessibility(long id, long frame, int[] nodes, String[] names) {
        accessibility.publish(id, frame, nodes, names);
    }

    public void requestAppUnlock(long id) {
        runOnUiThread(() -> {
            getWindow().addFlags(WindowManager.LayoutParams.FLAG_SECURE);
            appLockPrompt.request(id);
        });
    }

    public void cancelAppUnlock(long id) {
        appLockPrompt.cancel(id);
    }

    public void bindNativeSystemUi(long id) {
        systemUi.bind(id);
    }

    public void updateNativeSystemUi(long id, boolean lightBackground, boolean interceptBack) {
        systemUi.update(id, lightBackground, interceptBack);
    }

    public void startNativeForeground(long id, int kind) {
        runOnUiThread(() -> RemoteOperationsService.request(this, id, kind, resumed));
    }

    public static void retireNativeForeground(long id) {
        RemoteOperationsService.release(id);
    }

    public void setNativeContentProtected(boolean protect) {
        runOnUiThread(() -> {
            if (isDestroyed()) {
                return;
            }
            if (protect) {
                getWindow().addFlags(WindowManager.LayoutParams.FLAG_SECURE);
            } else {
                getWindow().clearFlags(WindowManager.LayoutParams.FLAG_SECURE);
            }
        });
    }

    public void openNativeEditor(long id, int mode, int limit, char[] text, int start, int end) {
        runOnUiThread(() -> {
            if (isDestroyed() || isFinishing() || !resumed || input == null) {
                Arrays.fill(text, '\0');
            } else {
                input.open(id, mode, limit, text, start, end);
            }
        });
    }

    public void closeNativeEditor(long id) {
        runOnUiThread(() -> { if (input != null) input.close(id); });
    }

    public void selectNativeEditor(long id, int start, int end) {
        runOnUiThread(() -> { if (input != null) input.select(id, start, end); });
    }

    public String readClipboardText() {
        ClipboardManager clipboard = getSystemService(ClipboardManager.class);
        ClipData clip = clipboard == null ? null : clipboard.getPrimaryClip();
        if (clip == null || clip.getItemCount() == 0) return null;
        CharSequence text = clip.getItemAt(0).getText();
        return text == null || text.length() > 65536 ? null : text.toString();
    }

    public void copyClipboardText(String text) {
        runOnUiThread(() -> {
            ClipboardManager clipboard = getSystemService(ClipboardManager.class);
            if (clipboard != null && !isDestroyed()) {
                clipboard.setPrimaryClip(ClipData.newPlainText("RUSerBox", text));
            }
        });
    }

    public static byte[] wrapClientMasterKey(byte[] aad, byte[] key) {
        return ClientKeystore.wrap(aad, key);
    }

    public static byte[] unwrapClientMasterKey(byte[] aad, byte[] wrapped) {
        return ClientKeystore.unwrap(aad, wrapped);
    }

    public void requestDocument(long id, String mimeType, String filename, boolean named) {
        documents.request(id, mimeType, filename, named);
    }

    public void cancelDocument(long id) {
        documents.cancel(id);
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        if (!documents.activityResult(requestCode, resultCode, data)) {
            super.onActivityResult(requestCode, resultCode, data);
        }
    }

    @Override
    protected void onResume() {
        resumed = true;
        accessibility.resume();
        super.onResume();
    }

    @Override
    protected void onPause() {
        resumed = false;
        accessibility.pause();
        if (input != null) {
            input.clear();
        }
        super.onPause();
    }

    @Override
    protected void onDestroy() {
        if (input != null) {
            input.clear();
            input = null;
        }
        documents.destroy();
        appLockPrompt.destroy();
        systemUi.destroy();
        accessibility.destroy();
        super.onDestroy();
    }

    // Called by the native activity thread. Window callbacks belong to the UI thread.
    public void reportSurfaceStatus(String status) {
        Log.i("RUSerBox", status);
        runOnUiThread(() -> {
            if (!isDestroyed() && !isFinishing()) {
                setTitle(status);
            }
        });
    }
}
