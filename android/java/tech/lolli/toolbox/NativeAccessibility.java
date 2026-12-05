package tech.lolli.toolbox;

import android.graphics.Rect;
import android.os.Bundle;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.ViewParent;
import android.view.accessibility.AccessibilityEvent;
import android.view.accessibility.AccessibilityManager;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityNodeProvider;

/** Main-thread adapter for the small set of controls exposed by native layout. */
final class NativeAccessibility {
    private static final int STRIDE = 6;
    private static final int MAX_CONTROLS = 32;
    private static final int NONE = 0;

    private final NativeClientActivity activity;
    private final AccessibilityManager.TouchExplorationStateChangeListener listener;
    private AccessibilityManager manager;
    private Controls view;

    // Only one posted update waits on the UI thread. A newer layout replaces it.
    private final Object pendingLock = new Object();
    private Snapshot pending;
    private boolean posted;
    private boolean destroyed;

    private long bridge;
    private boolean resumed;
    private boolean active;
    private Snapshot current;

    private static final class Snapshot {
        final long bridge;
        final long frame;
        final int[] data;
        final String[] names;

        Snapshot(long bridge, long frame, int[] data, String[] names) {
            this.bridge = bridge;
            this.frame = frame;
            this.data = data;
            this.names = names;
        }

        int find(int id) {
            for (int index = 0; index < names.length; index++) {
                if (data[index * STRIDE] == id) return index;
            }
            return -1;
        }
    }

    NativeAccessibility(NativeClientActivity activity) {
        this.activity = activity;
        listener = enabled -> updateActivation();
    }

    void attach() {
        manager = activity.getSystemService(AccessibilityManager.class);
        view = new Controls();
        activity.getWindow().addContentView(view, new ViewGroup.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));
        if (manager != null) manager.addTouchExplorationStateChangeListener(listener);
    }

    void bind(long id) {
        activity.runOnUiThread(() -> {
            if (destroyed) return;
            bridge = id;
            if (active) stateChanged(bridge, true);
        });
    }

    void resume() {
        resumed = true;
        updateActivation();
    }

    void pause() {
        resumed = false;
        updateActivation();
    }

    void destroy() {
        pause();
        if (manager != null) manager.removeTouchExplorationStateChangeListener(listener);
        synchronized (pendingLock) {
            destroyed = true;
            pending = null;
        }
    }

    private void updateActivation() {
        boolean shouldBeActive = resumed && manager != null && manager.isTouchExplorationEnabled();
        if (active == shouldBeActive) return;
        active = shouldBeActive;
        if (!active) {
            view.clearSelection();
            current = null;
            synchronized (pendingLock) {
                pending = null;
            }
        }
        view.setImportantForAccessibility(active ? View.IMPORTANT_FOR_ACCESSIBILITY_YES
                : View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS);
        if (bridge != 0) stateChanged(bridge, active);
    }

    void publish(long id, long frame, int[] data, String[] names) {
        if (names.length > MAX_CONTROLS || data.length != names.length * STRIDE) return;
        synchronized (pendingLock) {
            if (destroyed) return;
            pending = new Snapshot(id, frame, data, names);
            if (posted) return;
            posted = true;
        }
        activity.runOnUiThread(this::takeUpdate);
    }

    private void takeUpdate() {
        Snapshot next;
        synchronized (pendingLock) {
            next = pending;
            pending = null;
            posted = false;
        }
        if (!active || destroyed || next == null || next.bridge != bridge) return;
        if (current != null && next.frame <= current.frame) return;
        view.retireMissing(next);
        current = next;
        view.contentChanged();
    }

    private final class Controls extends View {
        private int focused;
        private int hovered;
        private final Rect visible = new Rect();
        private final int[] offset = new int[2];

        Controls() {
            super(activity);
            setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS);
            setWillNotDraw(true);
            setFocusable(false);
        }

        private final AccessibilityNodeProvider provider = new AccessibilityNodeProvider() {
            @Override
            public AccessibilityNodeInfo createAccessibilityNodeInfo(int id) {
                if (!active) return null;
                if (id == HOST_VIEW_ID) {
                    AccessibilityNodeInfo root = new AccessibilityNodeInfo(Controls.this);
                    onInitializeAccessibilityNodeInfo(root);
                    if (current != null) {
                        for (int index = 0; index < current.names.length; index++) {
                            root.addChild(Controls.this, current.data[index * STRIDE]);
                        }
                    }
                    return root;
                }
                if (current == null) return null;
                int index = current.find(id);
                if (index < 0) return null;
                int start = index * STRIDE;
                Rect bounds = bounds(start);
                AccessibilityNodeInfo info = new AccessibilityNodeInfo(Controls.this, id);
                info.setParent(Controls.this);
                info.setPackageName(activity.getPackageName());
                info.setClassName("android.widget.Button");
                info.setText(current.names[index]);
                info.setFocusable(true);
                info.setAccessibilityFocused(focused == id);
                info.addAction(focused == id
                        ? AccessibilityNodeInfo.AccessibilityAction.ACTION_CLEAR_ACCESSIBILITY_FOCUS
                        : AccessibilityNodeInfo.AccessibilityAction.ACTION_ACCESSIBILITY_FOCUS);
                boolean enabled = (current.data[start + 5] & 1) != 0;
                info.setEnabled(enabled);
                info.setClickable(enabled);
                info.setSelected((current.data[start + 5] & 2) != 0);
                if (enabled) info.addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_CLICK);
                boolean onScreen = isShown() && getLocalVisibleRect(visible) && bounds.intersect(visible);
                getLocationOnScreen(offset);
                bounds.offset(offset[0], offset[1]);
                info.setBoundsInScreen(bounds);
                info.setVisibleToUser(onScreen);
                return info;
            }

            @Override
            public AccessibilityNodeInfo findFocus(int priority) {
                return priority == AccessibilityNodeInfo.FOCUS_ACCESSIBILITY && focused != NONE
                        ? createAccessibilityNodeInfo(focused) : null;
            }

            @Override
            public boolean performAction(int id, int action, Bundle arguments) {
                if (!active || current == null) return false;
                int index = current.find(id);
                if (index < 0) return false;
                switch (action) {
                    case AccessibilityNodeInfo.ACTION_ACCESSIBILITY_FOCUS:
                        if (focused == id) return false;
                        clearFocusEvent();
                        focused = id;
                        event(id, AccessibilityEvent.TYPE_VIEW_ACCESSIBILITY_FOCUSED);
                        return true;
                    case AccessibilityNodeInfo.ACTION_CLEAR_ACCESSIBILITY_FOCUS:
                        if (focused != id) return false;
                        clearFocusEvent();
                        return true;
                    case AccessibilityNodeInfo.ACTION_CLICK:
                        if ((current.data[index * STRIDE + 5] & 1) == 0
                                || !click(bridge, current.frame, id)) return false;
                        event(id, AccessibilityEvent.TYPE_VIEW_CLICKED);
                        return true;
                    default:
                        return false;
                }
            }
        };

        @Override
        public AccessibilityNodeProvider getAccessibilityNodeProvider() {
            return active ? provider : null;
        }

        @Override
        public boolean dispatchHoverEvent(MotionEvent event) {
            if (!active || current == null) return super.dispatchHoverEvent(event);
            int id = NONE;
            if (event.getActionMasked() == MotionEvent.ACTION_HOVER_ENTER
                    || event.getActionMasked() == MotionEvent.ACTION_HOVER_MOVE) {
                int x = (int) event.getX(), y = (int) event.getY();
                for (int start = current.data.length - STRIDE; start >= 0; start -= STRIDE) {
                    if (bounds(start).contains(x, y)) {
                        id = current.data[start];
                        break;
                    }
                }
            }
            boolean handled = id != NONE || hovered != NONE;
            if (id != hovered) {
                if (hovered != NONE) event(hovered, AccessibilityEvent.TYPE_VIEW_HOVER_EXIT);
                hovered = id;
                if (hovered != NONE) event(hovered, AccessibilityEvent.TYPE_VIEW_HOVER_ENTER);
            }
            return handled || super.dispatchHoverEvent(event);
        }

        private Rect bounds(int start) {
            int[] data = current.data;
            return new Rect(data[start + 1], data[start + 2], data[start + 3], data[start + 4]);
        }

        private void clearFocusEvent() {
            if (focused != NONE) {
                int previous = focused;
                focused = NONE;
                event(previous, AccessibilityEvent.TYPE_VIEW_ACCESSIBILITY_FOCUS_CLEARED);
            }
        }

        void clearSelection() {
            clearFocusEvent();
            if (hovered != NONE) event(hovered, AccessibilityEvent.TYPE_VIEW_HOVER_EXIT);
            hovered = NONE;
        }

        void retireMissing(Snapshot next) {
            if (focused != NONE && next.find(focused) < 0) clearFocusEvent();
            if (hovered != NONE && next.find(hovered) < 0) {
                event(hovered, AccessibilityEvent.TYPE_VIEW_HOVER_EXIT);
                hovered = NONE;
            }
        }

        void contentChanged() {
            AccessibilityEvent changed = new AccessibilityEvent(AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED);
            changed.setContentChangeTypes(AccessibilityEvent.CONTENT_CHANGE_TYPE_SUBTREE);
            changed.setSource(this);
            changed.setPackageName(activity.getPackageName());
            send(changed);
        }

        private void event(int id, int kind) {
            if (current == null) return;
            int index = current.find(id);
            if (index < 0) return;
            AccessibilityEvent event = new AccessibilityEvent(kind);
            event.setSource(this, id);
            event.setPackageName(activity.getPackageName());
            event.setClassName("android.widget.Button");
            event.setEnabled((current.data[index * STRIDE + 5] & 1) != 0);
            event.getText().add(current.names[index]);
            send(event);
        }

        private void send(AccessibilityEvent event) {
            ViewParent parent = getParent();
            if (parent != null && manager.isEnabled()) parent.requestSendAccessibilityEvent(this, event);
        }
    }

    private static native void stateChanged(long id, boolean active);
    private static native boolean click(long id, long frame, int control);
}
