package tech.lolli.toolbox;

import android.app.NativeActivity;
import android.content.Intent;
import android.util.Log;

/** Android window feedback during native surface initialization. */
public final class NativeClientActivity extends NativeActivity {
    private final SafDocuments documents = new SafDocuments(this);

    public static byte[] wrapClientMasterKey(byte[] aad, byte[] key) {
        return ClientKeystore.wrap(aad, key);
    }

    public static byte[] unwrapClientMasterKey(byte[] aad, byte[] wrapped) {
        return ClientKeystore.unwrap(aad, wrapped);
    }

    public void requestDocument(long id, String mimeType, String filename) {
        documents.request(id, mimeType, filename);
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
    protected void onDestroy() {
        documents.destroy();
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
