package io.github.mouseos.inocode;

import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.provider.Settings;
import java.util.Map;
import java.util.TreeMap;
import org.json.JSONException;
import org.json.JSONObject;

/** The installed apps, and the ones a model never operates. */
final class Apps {
    private Apps() {}

    /**
     * inocode itself, where a model would answer the questions put to the person, and the parts of the
     * system that hold its permissions.
     */
    static boolean closed(Context context, String name) {
        Intent settings = new Intent(Settings.ACTION_SETTINGS);
        ResolveInfo holder = context.getPackageManager().resolveActivity(settings, 0);
        return name.equals(context.getPackageName())
                || name.equals("com.android.systemui")
                || name.equals("com.android.settings")
                || (holder != null && name.equals(holder.activityInfo.packageName))
                || name.contains("permissioncontroller")
                || name.contains("packageinstaller");
    }

    /** The names of the apps with an icon, by their packages. */
    static Map<String, String> all(Context context) {
        PackageManager packages = context.getPackageManager();
        Intent icon = new Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER);
        Map<String, String> found = new TreeMap<>();
        for (ResolveInfo app : packages.queryIntentActivities(icon, 0)) {
            String name = app.activityInfo.packageName;
            if (!closed(context, name)) {
                found.put(name, app.loadLabel(packages).toString());
            }
        }
        return found;
    }

    static JSONObject find(Context context, String wanted) throws JSONException {
        Map<String, String> all = all(context);
        String name = wanted.trim();
        if (closed(context, name)) {
            throw new IllegalArgumentException(name + " is never operated by a model");
        }
        String found = all.containsKey(name) ? name : null;
        StringBuilder several = new StringBuilder();
        for (Map.Entry<String, String> app : all.entrySet()) {
            if (found == null || !found.equals(name)) {
                if (app.getValue().equalsIgnoreCase(name)) {
                    found = found == null ? app.getKey() : found;
                    several.append(' ').append(app.getKey());
                }
            }
        }
        if (several.toString().trim().contains(" ")) {
            throw new IllegalArgumentException(
                    "several apps are named " + name + "; give the package:" + several);
        }
        if (found == null) {
            throw new IllegalArgumentException(
                    "no app is named " + name + "; the action apps lists them");
        }
        return new JSONObject().put("package", found).put("label", all.get(found));
    }
}
