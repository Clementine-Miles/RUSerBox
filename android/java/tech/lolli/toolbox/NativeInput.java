package tech.lolli.toolbox;

import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.text.Editable;
import android.text.InputType;
import android.text.Selection;
import android.text.SpannableStringBuilder;
import android.text.TextUtils;
import android.view.KeyCharacterMap;
import android.view.KeyEvent;
import android.view.View;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputMethodManager;
import android.view.inputmethod.SurroundingText;
import android.view.inputmethod.TextAttribute;
import java.nio.CharBuffer;
import java.util.Arrays;

/** Owns the framework editor for one native focus generation. */
final class NativeInput extends View {
    private static final int EDIT = 1;
    private static final int PREEDIT = 2;
    private static final int COMMIT = 3;
    private static final int DELETE = 4;
    private static final int ENTER = 5;
    private static final int REJECTED = 6;
    private static final int PASSWORD = 2;
    private static final int TERMINAL = 3;
    private static final int MULTILINE = 4;
    private static final int MAX_TEXT = 4096;
    private static final int MAX_REMOTE_DELETE = 64;

    private Connection connection;
    private long latestGeneration;
    private boolean showPending;

    private static native boolean deliver(
        long generation, int kind, char[] text, int anchor, int cursor, int composingStart, int composingEnd
    );

    NativeInput(Context context) {
        super(context);
        setFocusable(false);
        setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_NO);
    }

    void open(long generation, int mode, int limit, char[] text, int anchor, int cursor) {
        try {
            if (!isAttachedToWindow() || generation <= latestGeneration || limit < 1
                    || limit > MAX_TEXT || !validSize(CharBuffer.wrap(text), limit)) {
                return;
            }
            latestGeneration = generation;
            if (connection != null) {
                connection.invalidate();
            }
            Editable buffer = new SpannableStringBuilder(CharBuffer.wrap(text));
            connection = new Connection(generation, mode, limit, buffer);
            connection.moveSelection(anchor, cursor);
        } finally {
            Arrays.fill(text, '\0');
        }
        setFocusableInTouchMode(true);
        requestFocus();
        InputMethodManager manager = manager();
        if (manager != null) {
            manager.restartInput(this);
            showPending = true;
            post(this::showIfFocused);
        }
    }

    void close(long generation) {
        latestGeneration = Math.max(latestGeneration, generation);
        if (connection != null && connection.generation == generation) {
            clear();
        }
    }

    void clear() {
        showPending = false;
        if (connection == null) {
            return;
        }
        connection.invalidate();
        connection = null;
        InputMethodManager manager = manager();
        if (manager != null && isAttachedToWindow()) {
            manager.restartInput(this);
            manager.hideSoftInputFromWindow(getWindowToken(), 0);
        }
        setFocusableInTouchMode(false);
        setFocusable(false);
        clearFocus();
    }

    void select(long generation, int anchor, int cursor) {
        if (connection != null && connection.generation == generation) {
            connection.moveSelection(anchor, cursor);
            connection.notifySelection();
        }
    }

    private void showIfFocused() {
        InputMethodManager manager = manager();
        if (showPending && connection != null && hasFocus() && hasWindowFocus() && manager != null) {
            showPending = !manager.showSoftInput(this, InputMethodManager.SHOW_IMPLICIT);
        }
    }

    @Override
    public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        if (focused) {
            post(this::showIfFocused);
        } else if (connection != null) {
            connection.cancelPreedit();
        }
    }

    @Override
    protected void onDetachedFromWindow() {
        clear();
        super.onDetachedFromWindow();
    }

    @Override
    public boolean onCheckIsTextEditor() {
        return connection != null;
    }

    @Override
    public InputConnection onCreateInputConnection(EditorInfo info) {
        if (connection == null) {
            return null;
        }
        // Android can rebind the IME within one native generation. The old
        // binder's late finish/close calls must not mutate the shared Editable.
        Connection previous = connection;
        previous.finishComposingText();
        previous.finishBatch();
        previous.valid = false;
        connection = new Connection(previous.generation, previous.mode, previous.limit, previous.buffer);
        int mode = connection.mode;
        info.inputType = switch (mode) {
            case 1 -> InputType.TYPE_CLASS_NUMBER;
            case PASSWORD -> InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_PASSWORD;
            case TERMINAL -> InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS;
            case MULTILINE -> InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_MULTI_LINE
                | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS;
            default -> InputType.TYPE_CLASS_TEXT;
        };
        info.imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI | EditorInfo.IME_FLAG_NO_FULLSCREEN
            | EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
            | (mode == TERMINAL || mode == MULTILINE
                ? EditorInfo.IME_ACTION_NONE : EditorInfo.IME_ACTION_DONE);
        info.initialSelStart = Selection.getSelectionStart(connection.buffer);
        info.initialSelEnd = Selection.getSelectionEnd(connection.buffer);
        return connection;
    }

    @Override
    public boolean onKeyDown(int keyCode, KeyEvent event) {
        // NativeActivity gives the framework any field-editing hardware key
        // left unhandled by Rust. Terminal hardware keys stay in Rust.
        if (connection != null && !connection.terminal() && connection.ownsKey(event)) {
            connection.fieldKey(event);
            return true;
        }
        return super.onKeyDown(keyCode, event);
    }

    private InputMethodManager manager() {
        return getContext().getSystemService(InputMethodManager.class);
    }

    private static boolean validSize(CharSequence text, int points) {
        return text != null && text.length() <= MAX_TEXT && validUtf16(text)
            && Character.codePointCount(text, 0, text.length()) <= points;
    }

    private static boolean validUtf16(CharSequence text) {
        for (int i = 0; i < text.length(); ++i) {
            char unit = text.charAt(i);
            if (Character.isHighSurrogate(unit)) {
                if (++i == text.length() || !Character.isLowSurrogate(text.charAt(i))) {
                    return false;
                }
            } else if (Character.isLowSurrogate(unit)) {
                return false;
            }
        }
        return true;
    }

    private final class Connection extends BaseInputConnection {
        final Editable buffer;
        final long generation;
        final int mode;
        final int limit;
        private boolean valid = true;
        private int accent;
        private int batchDepth;
        private boolean selectionPending;
        private boolean visualPending;

        Connection(long generation, int mode, int limit, Editable buffer) {
            super(NativeInput.this, true);
            this.generation = generation;
            this.mode = mode;
            this.limit = limit;
            this.buffer = buffer;
        }

        private boolean terminal() {
            return mode == TERMINAL;
        }

        private boolean privateText() {
            return !valid || mode == PASSWORD;
        }

        @Override
        public Editable getEditable() {
            return valid ? buffer : null;
        }

        @Override
        public CharSequence getTextBeforeCursor(int length, int flags) {
            return privateText() || length < 0 ? null : super.getTextBeforeCursor(length, flags);
        }

        @Override
        public CharSequence getTextAfterCursor(int length, int flags) {
            return privateText() || length < 0 ? null : super.getTextAfterCursor(length, flags);
        }

        @Override
        public CharSequence getSelectedText(int flags) {
            return privateText() ? null : super.getSelectedText(flags);
        }

        @Override
        public SurroundingText getSurroundingText(int before, int after, int flags) {
            return privateText() || before < 0 || after < 0 ? null : super.getSurroundingText(before, after, flags);
        }

        @Override
        public int getCursorCapsMode(int reqModes) {
            return privateText() ? 0 : super.getCursorCapsMode(reqModes);
        }

        void invalidate() {
            valid = false;
            wipe();
        }

        private void wipe() {
            accent = 0;
            removeComposingSpans(buffer);
            if (mode == PASSWORD && buffer.length() > 0) {
                // Overwrite the visible units before clearing the Editable.
                buffer.replace(0, buffer.length(), CharBuffer.wrap(new char[buffer.length()]));
            }
            buffer.clear();
            Selection.setSelection(buffer, 0);
        }

        void cancelPreedit() {
            accent = 0;
            if (valid && terminal() && buffer.length() != 0) {
                wipe();
                changed();
            }
            // A disconnected or hidden IME may never end an open batch.
            finishBatch();
        }

        @Override
        public void closeConnection() {
            // For an active generation the field still owns its local text.
            // A retired binder cannot touch the editor that replaced it.
            if (valid) {
                super.closeConnection();
                finishBatch();
                valid = false;
                if (connection == this) {
                    connection = new Connection(generation, mode, limit, buffer);
                }
            }
        }

        private boolean boundary(int index) {
            return index >= 0 && index <= buffer.length()
                && (index == 0 || index == buffer.length()
                    || !Character.isSurrogatePair(buffer.charAt(index - 1), buffer.charAt(index)));
        }

        private int safeCursor(int index) {
            int clamped = Math.max(0, Math.min(buffer.length(), index));
            return boundary(clamped) ? clamped : clamped - 1;
        }

        void moveSelection(int anchor, int cursor) {
            Selection.setSelection(buffer, safeCursor(anchor), safeCursor(cursor));
        }

        void notifySelection() {
            if (valid) {
                selectionPending = true;
                if (batchDepth == 0) flushUpdates();
            }
        }

        @Override
        public boolean beginBatchEdit() {
            if (!valid || batchDepth == Integer.MAX_VALUE) return false;
            ++batchDepth;
            return true;
        }

        @Override
        public boolean endBatchEdit() {
            if (!valid || batchDepth == 0) return false;
            if (--batchDepth == 0) flushUpdates();
            return batchDepth > 0;
        }

        void finishBatch() {
            batchDepth = 0;
            flushUpdates();
        }

        private boolean flushUpdates() {
            if (!valid) return false;
            if (selectionPending) {
                selectionPending = false;
                InputMethodManager manager = manager();
                if (manager != null) {
                    manager.updateSelection(NativeInput.this, Selection.getSelectionStart(buffer),
                        Selection.getSelectionEnd(buffer), getComposingSpanStart(buffer),
                        getComposingSpanEnd(buffer));
                }
            }
            if (!visualPending) return true;
            visualPending = false;
            return publish(terminal() ? PREEDIT : EDIT, buffer, Selection.getSelectionStart(buffer),
                Selection.getSelectionEnd(buffer), getComposingSpanStart(buffer), getComposingSpanEnd(buffer));
        }

        private boolean rejectEdit() {
            if (valid) deliver(generation, REJECTED, new char[0], 0, 0, -1, -1);
            return false;
        }

        private boolean publish(int kind, CharSequence text, int anchor, int cursor, int start, int end) {
            if (!valid) return false;
            // Only the focused terminal may submit explicit input. A still-live
            // binder can outlast the framework's window focus callback.
            if (kind >= COMMIT && (!hasFocus() || !hasWindowFocus())) return false;
            if (!validSize(text, limit)) return kind >= COMMIT ? rejectEdit() : false;
            char[] units = new char[text.length()];
            for (int index = 0; index < units.length; ++index) {
                units[index] = text.charAt(index);
            }
            try {
                return deliver(generation, kind, units, anchor, cursor, start, end);
            } finally {
                Arrays.fill(units, '\0');
            }
        }

        private boolean changed() {
            moveSelection(Selection.getSelectionStart(buffer), Selection.getSelectionEnd(buffer));
            visualPending = true;
            selectionPending = true;
            return batchDepth != 0 || flushUpdates();
        }

        private boolean fits(CharSequence text, int first, int last) {
            if (!valid || text == null || !boundary(first) || !boundary(last) || first > last
                    || text.length() > MAX_TEXT - (buffer.length() - last + first)
                    || !validUtf16(text)) {
                return false;
            }
            int outside = Character.codePointCount(buffer, 0, first)
                + Character.codePointCount(buffer, last, buffer.length());
            return Character.codePointCount(text, 0, text.length()) <= limit - outside;
        }

        private boolean fitsComposition(CharSequence text) {
            int a = getComposingSpanStart(buffer);
            int b = getComposingSpanEnd(buffer);
            if (a < 0 || b < 0) {
                a = Selection.getSelectionStart(buffer);
                b = Selection.getSelectionEnd(buffer);
            }
            return fits(text, Math.min(a, b), Math.max(a, b));
        }

        private int cursorDelta(int position) {
            return Math.max(-MAX_TEXT - 1, Math.min(MAX_TEXT + 1, position));
        }

        @Override
        public boolean setSelection(int start, int end) {
            return valid && boundary(start) && boundary(end) && super.setSelection(start, end) && changed();
        }

        @Override
        public boolean setComposingRegion(int start, int end) {
            if (!valid || start < 0 || end < 0) return false;
            return super.setComposingRegion(safeCursor(start), safeCursor(end)) && changed();
        }

        @Override
        public boolean setComposingText(CharSequence text, int position) {
            return fitsComposition(text)
                && super.setComposingText(text, cursorDelta(position)) && changed();
        }

        @Override
        public boolean commitText(CharSequence text, int position) {
            if (terminal()) {
                if (!publish(COMMIT, text, 0, 0, -1, -1)) {
                    return false;
                }
                wipe();
                changed();
                return true;
            }
            if (!fitsComposition(text)) return rejectEdit();
            return super.commitText(text, cursorDelta(position)) && changed();
        }

        @Override
        public boolean replaceText(int start, int end, CharSequence text, int position, TextAttribute attributes) {
            if (!valid || !boundary(start) || !boundary(end)) {
                return false;
            }
            if (terminal()) {
                // Only the local preedit is addressable in this connection.
                if (Math.min(start, end) != 0 || Math.max(start, end) != buffer.length()) {
                    return false;
                }
                return commitText(text, position);
            }
            int first = Math.min(start, end);
            int last = Math.max(start, end);
            if (!fits(text, first, last)) return rejectEdit();
            removeComposingSpans(buffer);
            buffer.replace(first, last, text);
            int cursor = first + cursorDelta(position) + (position > 0 ? text.length() - 1 : 0);
            moveSelection(cursor, cursor);
            return changed();
        }

        @Override
        public boolean finishComposingText() {
            if (!valid) {
                return false;
            }
            if (terminal()) {
                wipe();
                return changed();
            }
            return super.finishComposingText() && changed();
        }

        private boolean deleteRemote(int before, int after) {
            if (before > MAX_REMOTE_DELETE || after > MAX_REMOTE_DELETE) return rejectEdit();
            return publish(DELETE, "", before, after, -1, -1);
        }

        @Override
        public boolean deleteSurroundingText(int before, int after) {
            if (!valid || before < 0 || after < 0 || before > MAX_TEXT || after > MAX_TEXT) {
                return false;
            }
            if (terminal() && buffer.length() == 0) {
                return deleteRemote(before, after);
            }
            int leading = Math.min(Selection.getSelectionStart(buffer), Selection.getSelectionEnd(buffer));
            int trailing = Math.max(Selection.getSelectionStart(buffer), Selection.getSelectionEnd(buffer));
            int composingStart = getComposingSpanStart(buffer);
            int composingEnd = getComposingSpanEnd(buffer);
            if (composingStart >= 0 && composingEnd >= 0) {
                // BaseInputConnection deletes outside the composing span and selection.
                leading = Math.min(leading, Math.min(composingStart, composingEnd));
                trailing = Math.max(trailing, Math.max(composingStart, composingEnd));
            }
            int start = Math.max(0, leading - before);
            int end = Math.min(buffer.length(), trailing + after);
            if (!boundary(start)) ++before;
            if (!boundary(end)) ++after;
            return super.deleteSurroundingText(before, after) && changed();
        }

        @Override
        public boolean deleteSurroundingTextInCodePoints(int before, int after) {
            if (!valid || before < 0 || after < 0 || before > limit || after > limit) {
                return false;
            }
            if (terminal() && buffer.length() == 0) {
                return deleteRemote(before, after);
            }
            return super.deleteSurroundingTextInCodePoints(before, after) && changed();
        }

        @Override
        public boolean performEditorAction(int action) {
            if (!valid) {
                return false;
            }
            if (terminal()) {
                return (action == EditorInfo.IME_ACTION_NONE || action == EditorInfo.IME_ACTION_DONE)
                    && buffer.length() == 0 && publish(ENTER, "", 0, 0, -1, -1);
            }
            if (mode == MULTILINE && action == EditorInfo.IME_ACTION_NONE) {
                return commitText("\n", 1);
            }
            finishComposingText();
            InputMethodManager manager = manager();
            if (manager != null) {
                showPending = false;
                manager.hideSoftInputFromWindow(getWindowToken(), 0);
            }
            return true;
        }

        @Override
        public boolean performContextMenuAction(int action) {
            if (!valid || terminal()) {
                return false;
            }
            int a = Selection.getSelectionStart(buffer);
            int b = Selection.getSelectionEnd(buffer);
            int first = Math.min(a, b);
            int last = Math.max(a, b);
            ClipboardManager clipboard = getContext().getSystemService(ClipboardManager.class);
            switch (action) {
                case android.R.id.selectAll:
                    return setSelection(0, buffer.length());
                case android.R.id.copy:
                case android.R.id.cut:
                    if (privateText() || clipboard == null || first == last) return false;
                    clipboard.setPrimaryClip(ClipData.newPlainText("RUSerBox", buffer.subSequence(first, last).toString()));
                    return action == android.R.id.copy || replaceSelection("", first, last);
                case android.R.id.paste:
                case android.R.id.pasteAsPlainText:
                    if (clipboard == null) return false;
                    ClipData clip = clipboard.getPrimaryClip();
                    if (clip == null || clip.getItemCount() == 0) return false;
                    CharSequence text = clip.getItemAt(0).getText();
                    if (!fits(text, first, last)) return false;
                    // Copy plain UTF-16 units. Clipboard spans do not become composing spans.
                    char[] units = new char[text.length()];
                    TextUtils.getChars(text, 0, units.length, units, 0);
                    try {
                        return replaceSelection(CharBuffer.wrap(units), first, last);
                    } finally {
                        Arrays.fill(units, '\0');
                    }
                default:
                    return false;
            }
        }

        private boolean replaceSelection(CharSequence text, int start, int end) {
            if (!fits(text, start, end)) return rejectEdit();
            removeComposingSpans(buffer);
            buffer.replace(start, end, text);
            Selection.setSelection(buffer, start + text.length());
            return changed();
        }

        @Override
        public boolean sendKeyEvent(KeyEvent event) {
            if (!valid) return false;
            if (ownsKey(event)) {
                return event.getAction() != KeyEvent.ACTION_DOWN
                    || (terminal() ? terminalImeKey(event) : fieldKey(event));
            }
            // The framework dispatches unsupported synthesized keys to the native queue after IME.
            super.sendKeyEvent(event);
            return true;
        }

        private boolean ownsKey(KeyEvent event) {
            if (terminal() && (event.isCtrlPressed() || event.isAltPressed() || event.isMetaPressed())) {
                return false;
            }
            int code = event.getKeyCode();
            if (code == KeyEvent.KEYCODE_DEL || code == KeyEvent.KEYCODE_FORWARD_DEL
                    || code == KeyEvent.KEYCODE_ENTER || code == KeyEvent.KEYCODE_NUMPAD_ENTER) return true;
            if (!terminal() && (code == KeyEvent.KEYCODE_DPAD_LEFT || code == KeyEvent.KEYCODE_DPAD_RIGHT
                    || code == KeyEvent.KEYCODE_MOVE_HOME || code == KeyEvent.KEYCODE_MOVE_END)) return true;
            if (event.isCtrlPressed()) {
                return !terminal() && (code == KeyEvent.KEYCODE_A || code == KeyEvent.KEYCODE_C
                    || code == KeyEvent.KEYCODE_X || code == KeyEvent.KEYCODE_V);
            }
            int point = event.getUnicodeChar();
            return (point & KeyCharacterMap.COMBINING_ACCENT) != 0
                || Character.isValidCodePoint(point) && !Character.isISOControl(point);
        }

        private boolean terminalImeKey(KeyEvent event) {
            return switch (event.getKeyCode()) {
                case KeyEvent.KEYCODE_DEL -> buffer.length() == 0 ? deleteRemote(1, 0) : fieldKey(event);
                case KeyEvent.KEYCODE_FORWARD_DEL -> buffer.length() == 0 ? deleteRemote(0, 1) : fieldKey(event);
                case KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> performEditorAction(EditorInfo.IME_ACTION_NONE);
                default -> !event.isCtrlPressed() && !event.isAltPressed() && !event.isMetaPressed()
                    && insertKey(event.getUnicodeChar(), 0, 0);
            };
        }

        boolean fieldKey(KeyEvent event) {
            if (!valid) return false;
            if (event.isCtrlPressed()) {
                int action = switch (event.getKeyCode()) {
                    case KeyEvent.KEYCODE_A -> android.R.id.selectAll;
                    case KeyEvent.KEYCODE_C -> android.R.id.copy;
                    case KeyEvent.KEYCODE_X -> android.R.id.cut;
                    case KeyEvent.KEYCODE_V -> android.R.id.paste;
                    default -> 0;
                };
                if (action != 0) {
                    performContextMenuAction(action);
                    return true;
                }
            }
            int anchor = Selection.getSelectionStart(buffer);
            int cursor = Selection.getSelectionEnd(buffer);
            int first = Math.min(anchor, cursor);
            int last = Math.max(anchor, cursor);
            switch (event.getKeyCode()) {
                case KeyEvent.KEYCODE_DEL:
                case KeyEvent.KEYCODE_FORWARD_DEL:
                    boolean backwards = event.getKeyCode() == KeyEvent.KEYCODE_DEL;
                    if (first == last) {
                        if (backwards && first > 0) first = Character.offsetByCodePoints(buffer, first, -1);
                        if (!backwards && last < buffer.length()) last = Character.offsetByCodePoints(buffer, last, 1);
                    }
                    accent = 0;
                    return first == last || replaceSelection("", first, last);
                case KeyEvent.KEYCODE_DPAD_LEFT:
                case KeyEvent.KEYCODE_DPAD_RIGHT:
                case KeyEvent.KEYCODE_MOVE_HOME:
                case KeyEvent.KEYCODE_MOVE_END:
                    boolean extend = event.isShiftPressed();
                    int next = switch (event.getKeyCode()) {
                        case KeyEvent.KEYCODE_MOVE_HOME -> 0;
                        case KeyEvent.KEYCODE_MOVE_END -> buffer.length();
                        case KeyEvent.KEYCODE_DPAD_LEFT -> !extend && first != last ? first
                            : cursor > 0 ? Character.offsetByCodePoints(buffer, cursor, -1) : cursor;
                        default -> !extend && first != last ? last : cursor < buffer.length()
                            ? Character.offsetByCodePoints(buffer, cursor, 1) : cursor;
                    };
                    accent = 0;
                    return setSelection(extend ? anchor : next, next);
                case KeyEvent.KEYCODE_ENTER:
                case KeyEvent.KEYCODE_NUMPAD_ENTER:
                    return mode == MULTILINE
                        ? commitText("\n", 1) : performEditorAction(EditorInfo.IME_ACTION_DONE);
                default:
                    return insertKey(event.getUnicodeChar(), first, last);
            }
        }

        private boolean insertKey(int key, int start, int end) {
            if ((key & KeyCharacterMap.COMBINING_ACCENT) != 0) {
                accent = key & KeyCharacterMap.COMBINING_ACCENT_MASK;
                return true;
            }
            if (!Character.isValidCodePoint(key) || Character.isISOControl(key)) return false;
            char[] units = new char[4];
            int length = 0;
            if (accent != 0) {
                int combined = KeyEvent.getDeadChar(accent, key);
                if (combined != 0) {
                    key = combined;
                } else {
                    length = Character.toChars(accent, units, 0);
                }
            }
            length += Character.toChars(key, units, length);
            accent = 0;
            try {
                CharSequence text = CharBuffer.wrap(units, 0, length);
                return terminal() ? commitText(text, 1) : replaceSelection(text, start, end);
            } finally {
                Arrays.fill(units, '\0');
            }
        }
    }
}
