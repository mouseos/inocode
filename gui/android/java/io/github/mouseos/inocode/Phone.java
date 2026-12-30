package io.github.mouseos.inocode;

import android.Manifest;
import android.app.Activity;
import android.app.NotificationManager;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.net.Uri;
import android.os.Build;
import android.os.Environment;
import android.provider.Settings;
import java.net.SocketException;

/** What the window asks of the phone (gui/src/platform.rs). */
public final class Phone {
    private Phone() {}

    /** Hands {@code action} to the service that runs the server. */
    public static void server(Activity window, String action) {
        Intent intent = new Intent(window, ServerService.class).setAction(action);
        window.startForegroundService(intent);
    }

    /** Whether the server reaches the files of the phone, not only the app's own. */
    public static boolean files(Activity window) {
        return Build.VERSION.SDK_INT >= 30
                ? Environment.isExternalStorageManager()
                : has(window, Manifest.permission.WRITE_EXTERNAL_STORAGE);
    }

    public static void askFiles(Activity window) {
        if (Build.VERSION.SDK_INT < 30 && !files(window)) {
            window.requestPermissions(
                    new String[] {Manifest.permission.WRITE_EXTERNAL_STORAGE}, 1);
            return;
        }
        String page = Build.VERSION.SDK_INT < 30
                ? Settings.ACTION_APPLICATION_DETAILS_SETTINGS
                : Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION;
        window.startActivity(new Intent(
                page, Uri.fromParts("package", window.getPackageName(), null)));
    }

    /** Whether the person turned on the operation of other apps. */
    public static boolean screen(Activity window) {
        String on = Settings.Secure.getString(
                window.getContentResolver(), Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES);
        String own = window.getPackageName() + "/" + ScreenService.class.getName();
        String shortened = window.getPackageName() + "/.ScreenService";
        for (String each : on == null ? new String[0] : on.split(":")) {
            if (each.equals(own) || each.equals(shortened)) {
                return true;
            }
        }
        return false;
    }

    public static void askScreen(Activity window) {
        window.startActivity(new Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS));
    }

    public static boolean notices(Activity window) {
        return window.getSystemService(NotificationManager.class).areNotificationsEnabled();
    }

    public static void askNotices(Activity window) {
        if (Build.VERSION.SDK_INT >= 33) {
            window.requestPermissions(new String[] {Manifest.permission.POST_NOTIFICATIONS}, 2);
        }
    }

    public static void openNotices(Activity window) {
        window.startActivity(new Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                .putExtra(Settings.EXTRA_APP_PACKAGE, window.getPackageName()));
    }

    /** The phone's address in its tailnet, or an empty text. */
    public static String address() throws SocketException {
        String found = Network.tailnet();
        return found == null ? "" : found;
    }

    private static boolean has(Context context, String permission) {
        return context.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED;
    }
}
