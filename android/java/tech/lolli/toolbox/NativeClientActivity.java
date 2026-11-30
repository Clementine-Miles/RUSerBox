package tech.lolli.toolbox;

import android.app.NativeActivity;
import android.util.Log;

/** Android window feedback during native surface initialization. */
public final class NativeClientActivity extends NativeActivity {
    public static byte[] wrapClientMasterKey(byte[] aad, byte[] key) {
        return ClientKeystore.wrap(aad, key);
    }

    public static byte[] unwrapClientMasterKey(byte[] aad, byte[] wrapped) {
        return ClientKeystore.unwrap(aad, wrapped);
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
