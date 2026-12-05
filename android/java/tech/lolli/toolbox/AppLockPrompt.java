package tech.lolli.toolbox;

import android.app.Activity;
import android.hardware.biometrics.BiometricManager;
import android.hardware.biometrics.BiometricPrompt;
import android.os.CancellationSignal;

/** Device authentication for the native app lock. Request state belongs to the main thread. */
final class AppLockPrompt {
    private static final int AUTHENTICATORS = BiometricManager.Authenticators.BIOMETRIC_STRONG
            | BiometricManager.Authenticators.DEVICE_CREDENTIAL;
    private static final int AUTHENTICATED = 0;
    private static final int CANCELLED = 1;
    private static final int UNAVAILABLE = 2;
    private static final int NOT_ENROLLED = 3;
    private static final int LOCKOUT = 4;
    private static final int CLOSED = 5;
    private static final int BUSY = 6;
    private static final int TIMED_OUT = 7;

    private final Activity activity;
    private Request active;
    private boolean destroyed;

    private static final class Request {
        final long id;
        final CancellationSignal signal = new CancellationSignal();

        Request(long id) {
            this.id = id;
        }
    }

    AppLockPrompt(Activity activity) {
        this.activity = activity;
    }

    void request(long id) {
        activity.runOnUiThread(() -> open(id));
    }

    private void open(long id) {
        if (destroyed || activity.isDestroyed() || activity.isFinishing()) {
            deliver(id, CLOSED);
            return;
        }
        if (!activity.hasWindowFocus()) {
            deliver(id, CANCELLED);
            return;
        }
        if (active != null) {
            deliver(id, BUSY);
            return;
        }
        Request request = new Request(id);
        active = request;
        try {
            BiometricManager manager = activity.getSystemService(BiometricManager.class);
            int capability = manager == null
                    ? BiometricManager.BIOMETRIC_ERROR_HW_UNAVAILABLE
                    : manager.canAuthenticate(AUTHENTICATORS);
            if (capability != BiometricManager.BIOMETRIC_SUCCESS) {
                finish(request, capability == BiometricManager.BIOMETRIC_ERROR_NONE_ENROLLED
                        ? NOT_ENROLLED : UNAVAILABLE);
                return;
            }
            BiometricPrompt prompt = new BiometricPrompt.Builder(activity)
                    .setTitle("Unlock RUSerBox")
                    .setAllowedAuthenticators(AUTHENTICATORS)
                    .setConfirmationRequired(true)
                    .build();
            prompt.authenticate(request.signal, activity.getMainExecutor(),
                    new BiometricPrompt.AuthenticationCallback() {
                        @Override
                        public void onAuthenticationSucceeded(
                                BiometricPrompt.AuthenticationResult result) {
                            int type = result.getAuthenticationType();
                            finish(request, type == BiometricPrompt.AUTHENTICATION_RESULT_TYPE_BIOMETRIC
                                    || type == BiometricPrompt.AUTHENTICATION_RESULT_TYPE_DEVICE_CREDENTIAL
                                    ? AUTHENTICATED : UNAVAILABLE);
                        }

                        @Override
                        public void onAuthenticationError(int error, CharSequence message) {
                            finish(request, switch (error) {
                                case BiometricPrompt.BIOMETRIC_ERROR_CANCELED,
                                     BiometricPrompt.BIOMETRIC_ERROR_USER_CANCELED -> CANCELLED;
                                case BiometricPrompt.BIOMETRIC_ERROR_NO_BIOMETRICS,
                                     BiometricPrompt.BIOMETRIC_ERROR_NO_DEVICE_CREDENTIAL -> NOT_ENROLLED;
                                case BiometricPrompt.BIOMETRIC_ERROR_LOCKOUT,
                                     BiometricPrompt.BIOMETRIC_ERROR_LOCKOUT_PERMANENT -> LOCKOUT;
                                case BiometricPrompt.BIOMETRIC_ERROR_TIMEOUT -> TIMED_OUT;
                                default -> UNAVAILABLE;
                            });
                        }
                    });
        } catch (RuntimeException error) {
            finish(request, UNAVAILABLE);
        }
    }

    void cancel(long id) {
        activity.runOnUiThread(() -> {
            if (active != null && active.id == id) {
                retire(active, CANCELLED);
            }
        });
    }

    void destroy() {
        destroyed = true;
        if (active != null) {
            retire(active, CLOSED);
        }
    }

    private void retire(Request request, int status) {
        finish(request, status);
        try {
            request.signal.cancel();
        } catch (RuntimeException ignored) {
            // A closed framework service may fail cancellation. Its result is already stale.
        }
    }

    private void finish(Request request, int status) {
        if (active == request) {
            active = null;
            deliver(request.id, status);
        }
    }

    private static native void deliver(long id, int status);
}
