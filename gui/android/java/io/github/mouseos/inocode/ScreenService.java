package io.github.mouseos.inocode;

import android.accessibilityservice.AccessibilityService;
import android.accessibilityservice.GestureDescription;
import android.app.KeyguardManager;
import android.content.Context;
import android.content.Intent;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.Rect;
import android.os.Build;
import android.os.Bundle;
import android.os.SystemClock;
import android.text.InputType;
import android.util.Base64;
import android.view.Display;
import android.view.accessibility.AccessibilityEvent;
import android.view.accessibility.AccessibilityNodeInfo.AccessibilityAction;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityWindowInfo;
import java.io.ByteArrayOutputStream;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * Reads and operates the screens of the apps the person allowed. Which these are comes with each
 * request; everything here is refused for any other app.
 */
public final class ScreenService extends AccessibilityService {
    private static final int MOST_ELEMENTS = 400;
    private static final int LONGEST_TEXT = 300;
    private static final long SETTLE = 700;
    private static final long OPENING = 8_000;
    private static final long BUILDING = 3_000;
    private static final int TAP = 60;
    private static final int HOLD = 800;
    private static final int SWIPE = 350;

    private static volatile ScreenService connected;

    /** The elements of the last read. Numbers are never used twice, so an old one finds nothing. */
    private final Map<Integer, AccessibilityNodeInfo> elements = new LinkedHashMap<>();
    private int last;

    static boolean on() {
        return connected != null;
    }

    @Override
    protected void onServiceConnected() {
        connected = this;
        ServerService.refresh();
    }

    @Override
    public boolean onUnbind(Intent intent) {
        connected = null;
        ServerService.refresh();
        return false;
    }

    @Override
    public void onDestroy() {
        connected = null;
    }

    @Override
    public void onAccessibilityEvent(AccessibilityEvent event) {}

    @Override
    public void onInterrupt() {}

    /** Does the call unless `until`, of the time since the start, has passed. */
    static JSONObject run(Context context, JSONObject call, long until) throws Exception {
        ScreenService service = connected;
        if (service == null) {
            throw new IllegalStateException("the person has not turned on InoCode under "
                    + "Accessibility in the phone's settings");
        }
        synchronized (service) {
            if (SystemClock.elapsedRealtime() > until) {
                throw new IllegalStateException("the phone was busy for too long; nothing was done");
            }
            service.available();
            return service.operate(call);
        }
    }

    /** Refuses while the person keeps the screen to themself. */
    private void available() {
        if (ServerService.paused) {
            throw new IllegalStateException(
                    "the person paused the operation of other apps, from the notification");
        }
        if (getSystemService(KeyguardManager.class).isKeyguardLocked()) {
            throw new IllegalStateException("the phone is locked; the person unlocks it");
        }
    }

    private JSONObject operate(JSONObject call) throws Exception {
        Set<String> allowed = new HashSet<>();
        JSONArray names = call.getJSONArray("allowed");
        for (int i = 0; i < names.length(); i++) {
            if (!Apps.closed(this, names.getString(i))) {
                allowed.add(names.getString(i));
            }
        }
        String action = call.getString("action");
        switch (action) {
            case "apps":
                return said(apps());
            case "open":
                open(call.getString("app"), allowed);
                break;
            case "read":
            case "look":
                break;
            case "tap":
                press(call, allowed, TAP, AccessibilityNodeInfo.ACTION_CLICK);
                break;
            case "hold":
                press(call, allowed, HOLD, AccessibilityNodeInfo.ACTION_LONG_CLICK);
                break;
            case "type":
                type(element(call, allowed), call.getString("text"));
                break;
            case "swipe":
                int[] from = point(call, "point");
                int[] to = point(call, "to");
                front(allowed);
                reachable(from, allowed);
                Path path = new Path();
                path.moveTo(from[0], from[1]);
                path.lineTo(to[0], to[1]);
                gesture(path, SWIPE);
                break;
            case "key":
                key(call.getString("key"), allowed);
                break;
            default:
                throw new IllegalArgumentException("unknown action " + action);
        }
        long wait = (long) (call.optDouble("wait_seconds", 0) * 1000);
        boolean acts = !action.equals("read") && !action.equals("look");
        SystemClock.sleep(acts ? Math.max(wait, SETTLE) : wait);
        available();
        if (action.equals("look")) {
            front(allowed);
            return said("A picture of the screen.").put("image", picture(allowed));
        }
        try {
            return said(read(allowed));
        } catch (IllegalStateException elsewhere) {
            if (acts) {
                return said("Done. " + elsewhere.getMessage());
            }
            throw elsewhere;
        }
    }

    private static JSONObject said(String text) throws JSONException {
        return new JSONObject().put("text", text);
    }

    private String apps() {
        StringBuilder text = new StringBuilder();
        for (Map.Entry<String, String> app : Apps.all(this).entrySet()) {
            text.append(app.getValue()).append(" (").append(app.getKey()).append(")\n");
        }
        return text.toString();
    }

    private void open(String name, Set<String> allowed) {
        Intent intent = getPackageManager().getLaunchIntentForPackage(name);
        if (!allowed.contains(name) || intent == null) {
            throw new IllegalArgumentException(name + " cannot be opened");
        }
        startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
        long end = SystemClock.elapsedRealtime() + OPENING;
        while (!name.equals(frontName()) && SystemClock.elapsedRealtime() < end) {
            SystemClock.sleep(200);
        }
    }

    private static String owner(AccessibilityWindowInfo window) {
        AccessibilityNodeInfo root = window.getRoot();
        CharSequence name = root == null ? null : root.getPackageName();
        return name == null ? "" : name.toString();
    }

    /** The package of the uppermost app window. {@link #getWindows} lists from the top. */
    private String frontName() {
        for (AccessibilityWindowInfo window : getWindows()) {
            if (window.getType() == AccessibilityWindowInfo.TYPE_APPLICATION) {
                return owner(window);
            }
        }
        return "";
    }

    private String front(Set<String> allowed) {
        String name = frontName();
        if (!allowed.contains(name)) {
            throw new IllegalStateException("The app in front is "
                    + (name.isEmpty() ? "not known" : name)
                    + ", which the person did not allow in this thread.");
        }
        return name;
    }

    /** Refuses a point where another app's window would be touched. */
    private void reachable(int[] point, Set<String> allowed) {
        for (AccessibilityWindowInfo window : getWindows()) {
            Rect bounds = new Rect();
            window.getBoundsInScreen(bounds);
            if (bounds.contains(point[0], point[1])) {
                if (allowed.contains(owner(window))) {
                    return;
                }
                break;
            }
        }
        throw new IllegalStateException("there is no window of an allowed app at that point");
    }

    private AccessibilityNodeInfo element(JSONObject call, Set<String> allowed)
            throws JSONException {
        AccessibilityNodeInfo node = elements.get(call.getInt("element"));
        if (node == null || !node.refresh() || !node.isVisibleToUser()) {
            throw new IllegalStateException("the element is no longer on the screen; read it again");
        }
        front(allowed);
        if (node.getPackageName() == null
                || !allowed.contains(node.getPackageName().toString())) {
            throw new IllegalStateException("the element belongs to an app that is not allowed");
        }
        return node;
    }

    private static int[] point(JSONObject call, String name) throws JSONException {
        JSONArray given = call.getJSONArray(name);
        return new int[] {given.getInt(0), given.getInt(1)};
    }

    private void press(JSONObject call, Set<String> allowed, int length, int action)
            throws Exception {
        int[] point;
        if (call.isNull("element")) {
            if (call.isNull("point")) {
                throw new IllegalArgumentException("give the element or the point");
            }
            front(allowed);
            point = point(call, "point");
        } else {
            AccessibilityNodeInfo node = element(call, allowed);
            for (AccessibilityNodeInfo each = node; each != null; each = each.getParent()) {
                boolean takes = action == AccessibilityNodeInfo.ACTION_CLICK
                        ? each.isClickable() : each.isLongClickable();
                if (takes && each.isEnabled()) {
                    if (each.performAction(action)) {
                        return;
                    }
                    break;
                }
            }
            Rect bounds = new Rect();
            node.getBoundsInScreen(bounds);
            point = new int[] {bounds.centerX(), bounds.centerY()};
        }
        reachable(point, allowed);
        Path path = new Path();
        path.moveTo(point[0], point[1]);
        gesture(path, length);
    }

    private void gesture(Path path, int length) throws Exception {
        CompletableFuture<Boolean> done = new CompletableFuture<>();
        GestureDescription gesture = new GestureDescription.Builder()
                .addStroke(new GestureDescription.StrokeDescription(path, 0, length))
                .build();
        boolean sent = dispatchGesture(gesture, new GestureResultCallback() {
            @Override
            public void onCompleted(GestureDescription which) {
                done.complete(true);
            }

            @Override
            public void onCancelled(GestureDescription which) {
                done.complete(false);
            }
        }, null);
        if (!sent || !done.get(5, TimeUnit.SECONDS)) {
            throw new IllegalStateException("the touch was not carried out");
        }
    }

    /** Also a password field whose text the person or the model made visible. */
    private static boolean password(AccessibilityNodeInfo node) {
        int type = node.getInputType();
        int variation = type & InputType.TYPE_MASK_VARIATION;
        switch (type & InputType.TYPE_MASK_CLASS) {
            case InputType.TYPE_CLASS_TEXT:
                return node.isPassword()
                        || variation == InputType.TYPE_TEXT_VARIATION_PASSWORD
                        || variation == InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD
                        || variation == InputType.TYPE_TEXT_VARIATION_WEB_PASSWORD;
            case InputType.TYPE_CLASS_NUMBER:
                return node.isPassword()
                        || variation == InputType.TYPE_NUMBER_VARIATION_PASSWORD;
            default:
                return node.isPassword();
        }
    }

    private static void type(AccessibilityNodeInfo node, String text) {
        if (password(node)) {
            throw new IllegalStateException("a password field: the person fills it");
        }
        Bundle arguments = new Bundle();
        arguments.putCharSequence(
                AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text);
        if (!node.isEditable()
                || !node.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, arguments)) {
            throw new IllegalStateException("the element takes no text");
        }
    }

    private void key(String key, Set<String> allowed) {
        boolean done;
        switch (key) {
            case "home":
                front(allowed);
                done = performGlobalAction(GLOBAL_ACTION_HOME);
                break;
            case "back":
                front(allowed);
                done = performGlobalAction(GLOBAL_ACTION_BACK);
                break;
            case "enter":
                front(allowed);
                if (Build.VERSION.SDK_INT < 30) {
                    throw new IllegalStateException("enter needs Android 11");
                }
                AccessibilityNodeInfo field = findFocus(AccessibilityNodeInfo.FOCUS_INPUT);
                if (field == null || field.getPackageName() == null
                        || !allowed.contains(field.getPackageName().toString())) {
                    throw new IllegalStateException("no field of an allowed app has the focus");
                }
                done = field.performAction(AccessibilityAction.ACTION_IME_ENTER.getId());
                break;
            default:
                throw new IllegalArgumentException("unknown key " + key);
        }
        if (!done) {
            throw new IllegalStateException("the key " + key + " had no effect");
        }
    }

    private String read(Set<String> allowed) {
        elements.clear();
        StringBuilder text = new StringBuilder();
        // A screen that is just being built has no elements yet.
        long end = SystemClock.elapsedRealtime() + BUILDING;
        do {
            text.setLength(0);
            text.append("In front: ").append(front(allowed)).append('\n');
            for (AccessibilityWindowInfo window : getWindows()) {
                if (window.getType() == AccessibilityWindowInfo.TYPE_APPLICATION
                        && allowed.contains(owner(window))) {
                    add(window.getRoot(), 0, text);
                }
            }
            if (!elements.isEmpty()) {
                break;
            }
            SystemClock.sleep(200);
        } while (SystemClock.elapsedRealtime() < end);
        if (elements.size() >= MOST_ELEMENTS) {
            text.append("(more elements are not shown; swipe or look)\n");
        }
        return text.toString();
    }

    private void add(AccessibilityNodeInfo node, int depth, StringBuilder text) {
        if (node == null || !node.isVisibleToUser() || elements.size() >= MOST_ELEMENTS) {
            return;
        }
        String line = describe(node);
        if (line != null) {
            elements.put(++last, node);
            for (int i = 0; i < depth; i++) {
                text.append(' ');
            }
            text.append('[').append(last).append("] ").append(line).append('\n');
        }
        for (int i = 0; i < node.getChildCount(); i++) {
            add(node.getChild(i), line == null ? depth : depth + 1, text);
        }
    }

    /** One line about an element, or null when it neither says nor takes anything. */
    private static String describe(AccessibilityNodeInfo node) {
        List<String> marks = new ArrayList<>();
        if (password(node)) {
            marks.add("password");
        } else if (node.isEditable()) {
            marks.add("editable");
        }
        if (node.isClickable()) {
            marks.add("clickable");
        }
        if (node.isLongClickable()) {
            marks.add("holdable");
        }
        if (node.isScrollable()) {
            marks.add("scrollable");
        }
        if (node.isCheckable()) {
            marks.add(node.isChecked() ? "checked" : "unchecked");
        }
        if (node.isSelected()) {
            marks.add("selected");
        }
        if (node.isFocused()) {
            marks.add("focused");
        }
        CharSequence says = null;
        if (!password(node)) {
            says = node.getText();
            if (says == null || says.length() == 0) {
                says = node.getContentDescription();
            }
        }
        boolean silent = says == null || says.length() == 0;
        if (silent && marks.isEmpty()) {
            return null;
        }
        if (!node.isEnabled()) {
            marks.add("disabled");
        }
        String kind = node.getClassName() == null ? "View" : node.getClassName().toString();
        StringBuilder line = new StringBuilder(kind.substring(kind.lastIndexOf('.') + 1));
        if (!silent) {
            String whole = says.toString();
            boolean cut = whole.length() > LONGEST_TEXT;
            line.append(' ').append(quote(
                    cut ? whole.substring(0, LONGEST_TEXT) + "…" : whole));
        } else if (node.getHintText() != null && node.getHintText().length() > 0) {
            line.append(" empty, for ").append(quote(node.getHintText().toString()));
        }
        if (!marks.isEmpty()) {
            line.append(" (").append(String.join(", ", marks)).append(')');
        }
        Rect bounds = new Rect();
        node.getBoundsInScreen(bounds);
        return line.append(" at ").append(bounds.centerX()).append(',')
                .append(bounds.centerY()).toString();
    }

    private static String quote(String text) {
        return JSONObject.quote(text).replace("\\/", "/");
    }

    /** The screen as a JPEG, with only the windows of the allowed apps on it. */
    private String picture(Set<String> allowed) throws Exception {
        if (Build.VERSION.SDK_INT < 30) {
            throw new IllegalStateException("a picture of the screen needs Android 11");
        }
        CompletableFuture<Bitmap> taken = new CompletableFuture<>();
        takeScreenshot(Display.DEFAULT_DISPLAY, Runnable::run, new TakeScreenshotCallback() {
            @Override
            public void onSuccess(ScreenshotResult result) {
                Bitmap held = Bitmap.wrapHardwareBuffer(
                        result.getHardwareBuffer(), result.getColorSpace());
                taken.complete(held == null ? null : held.copy(Bitmap.Config.ARGB_8888, false));
                result.getHardwareBuffer().close();
            }

            @Override
            public void onFailure(int code) {
                taken.complete(null);
            }
        });
        Bitmap screen = taken.get(10, TimeUnit.SECONDS);
        if (screen == null) {
            throw new IllegalStateException("the phone gave no picture of this screen");
        }
        Bitmap shown = Bitmap.createBitmap(
                screen.getWidth(), screen.getHeight(), Bitmap.Config.ARGB_8888);
        Canvas canvas = new Canvas(shown);
        canvas.drawColor(Color.BLACK);
        Paint black = new Paint();
        black.setColor(Color.BLACK);
        List<AccessibilityWindowInfo> windows = getWindows();
        for (int i = windows.size() - 1; i >= 0; i--) {
            AccessibilityWindowInfo window = windows.get(i);
            Rect bounds = new Rect();
            window.getBoundsInScreen(bounds);
            if (allowed.contains(owner(window))) {
                canvas.drawBitmap(screen, bounds, bounds, null);
                cover(window.getRoot(), canvas, black);
            } else {
                canvas.drawRect(bounds, black);
            }
        }
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        shown.compress(Bitmap.CompressFormat.JPEG, 85, out);
        return Base64.encodeToString(out.toByteArray(), Base64.NO_WRAP);
    }

    private static void cover(AccessibilityNodeInfo node, Canvas canvas, Paint black) {
        if (node == null) {
            return;
        }
        if (password(node)) {
            Rect bounds = new Rect();
            node.getBoundsInScreen(bounds);
            canvas.drawRect(bounds, black);
        }
        for (int i = 0; i < node.getChildCount(); i++) {
            cover(node.getChild(i), canvas, black);
        }
    }
}
