package tech.lolli.toolbox;

import android.graphics.Color;
import android.graphics.Insets;
import android.os.Build;
import android.view.View;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.window.OnBackInvokedCallback;
import android.window.OnBackInvokedDispatcher;

/** Forwards framework window events. Rust owns the viewport and navigation. */
final class NativeSystemUi {
    private static final int SYSTEM_ICONS = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS
        | WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
    private static final int SYSTEM_INSETS = WindowInsets.Type.systemBars()
        | WindowInsets.Type.displayCutout();

    private final NativeClientActivity activity;
    private final View.OnLayoutChangeListener layout = (view, left, top, right, bottom,
            oldLeft, oldTop, oldRight, oldBottom) -> refresh(view.getRootWindowInsets());
    private View decor;
    private long owner;
    private boolean wantsBack;
    private boolean imeVisible;
    private Boolean light;
    private Boolean appliedLight;
    private OnBackInvokedCallback back;

    private static native void publishInsets(long owner, int width, int height,
        int left, int top, int right, int bottom);
    private static native void publishBack(long owner);

    NativeSystemUi(NativeClientActivity activity) {
        this.activity = activity;
    }

    void bind(long id) {
        activity.runOnUiThread(() -> {
            if (activity.isDestroyed() || activity.isFinishing() || id <= owner) {
                return;
            }
            unregisterBack();
            wantsBack = false;
            imeVisible = false;
            light = null;
            appliedLight = null;
            owner = id;
            if (decor == null) {
                Window window = activity.getWindow();
                configureWindow(window);
                decor = window.getDecorView();
                decor.setOnApplyWindowInsetsListener((view, insets) -> {
                    refresh(insets);
                    return view.onApplyWindowInsets(insets);
                });
                decor.addOnLayoutChangeListener(layout);
            }
            decor.requestApplyInsets();
            refresh(decor.getRootWindowInsets());
        });
    }

    @SuppressWarnings("deprecation")
    private static void configureWindow(Window window) {
        window.setDecorFitsSystemWindows(false);
        window.setStatusBarContrastEnforced(false);
        window.setNavigationBarContrastEnforced(false);
        if (Build.VERSION.SDK_INT < 35) {
            window.setStatusBarColor(Color.TRANSPARENT);
            window.setNavigationBarColor(Color.TRANSPARENT);
            window.setNavigationBarDividerColor(Color.TRANSPARENT);
        }
    }

    void update(long id, boolean lightBackground, boolean interceptBack) {
        activity.runOnUiThread(() -> {
            if (decor == null || owner != id || activity.isFinishing()) {
                return;
            }
            light = lightBackground;
            wantsBack = interceptBack;
            applyIcons();
            updateBack();
        });
    }

    private void refresh(WindowInsets insets) {
        if (decor == null || insets == null) {
            return;
        }
        imeVisible = insets.isVisible(WindowInsets.Type.ime());
        Insets safe = Insets.max(insets.getInsetsIgnoringVisibility(SYSTEM_INSETS),
            insets.getInsets(WindowInsets.Type.ime()));
        publishInsets(owner, decor.getWidth(), decor.getHeight(),
            safe.left, safe.top, safe.right, safe.bottom);
        applyIcons();
        updateBack();
    }

    private void applyIcons() {
        WindowInsetsController controller = decor.getWindowInsetsController();
        if (light != null && !light.equals(appliedLight) && controller != null) {
            controller.setSystemBarsAppearance(light ? SYSTEM_ICONS : 0, SYSTEM_ICONS);
            appliedLight = light;
        }
    }

    private void updateBack() {
        if (wantsBack && !imeVisible) {
            if (back == null) {
                long id = owner;
                back = () -> {
                    if (owner == id && wantsBack && !imeVisible && activity.hasWindowFocus()) {
                        publishBack(id);
                    }
                };
                activity.getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    OnBackInvokedDispatcher.PRIORITY_DEFAULT, back);
            }
        } else {
            unregisterBack();
        }
    }

    private void unregisterBack() {
        if (back != null) {
            activity.getOnBackInvokedDispatcher().unregisterOnBackInvokedCallback(back);
            back = null;
        }
    }

    void destroy() {
        unregisterBack();
        if (decor != null) {
            decor.setOnApplyWindowInsetsListener(null);
            decor.removeOnLayoutChangeListener(layout);
            decor = null;
        }
        owner = 0;
    }
}
