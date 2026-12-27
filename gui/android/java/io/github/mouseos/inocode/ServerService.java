package io.github.mouseos.inocode;

import android.app.ActivityManager;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.PowerManager;
import android.os.SystemClock;
import java.io.BufferedReader;
import java.io.File;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * Runs inocode-server on the phone and answers what it asks of the app, over the pipes of the
 * process (core/src/phone.rs). It is in a process of its own, so the server goes on when the window
 * is closed.
 */
public final class ServerService extends Service {
    static final String START = "start";
    static final String RESTART = "restart";
    static final String STOP = "stop";
    static final String PAUSE = "pause";

    private static final String RUNNING = "running";
    private static final String WAITING = "waiting";
    private static final int RUNNING_ID = 1;
    private static final int WAITING_ID = 2;
    private static final long LOG_KEPT = 5 * 1024 * 1024;
    /** A server that ends sooner than this after its start is not started again. */
    private static final long LIVED = 20_000;
    private static final long LOOKING = 3_000;
    /** How long the server waits for an answer, less the longest a call takes. */
    private static final long WAITED = 25_000;
    private static final long LONGEST_TURN = 6 * 60 * 60 * 1000;

    /** Whether the person stopped the operation of other apps, from the notification. */
    static volatile boolean paused;

    private static volatile ServerService shown;

    private final Handler main = new Handler(Looper.getMainLooper());
    private final ExecutorService work = Executors.newCachedThreadPool();
    private final Runnable tell = this::tell;
    /** The threads that wait for the person. */
    private int waits;
    private Process server;
    private PowerManager.WakeLock awake;

    /** Puts the notification up to date. */
    static void refresh() {
        ServerService service = shown;
        if (service != null) {
            service.getSystemService(NotificationManager.class)
                    .notify(RUNNING_ID, service.running());
        }
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    @Override
    public void onCreate() {
        NotificationManager notices = getSystemService(NotificationManager.class);
        notices.createNotificationChannel(new NotificationChannel(
                RUNNING, getString(R.string.channel_running), NotificationManager.IMPORTANCE_LOW));
        notices.createNotificationChannel(new NotificationChannel(
                WAITING, getString(R.string.channel_waiting), NotificationManager.IMPORTANCE_HIGH));
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int id) {
        if (Build.VERSION.SDK_INT >= 34) {
            startForeground(RUNNING_ID, running(), ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE);
        } else {
            startForeground(RUNNING_ID, running());
        }
        shown = this;
        String action = intent == null ? START : intent.getAction();
        if (STOP.equals(action)) {
            // An open window would start the server again.
            for (ActivityManager.AppTask task
                    : getSystemService(ActivityManager.class).getAppTasks()) {
                task.finishAndRemoveTask();
            }
            end();
            stopSelf();
            return START_NOT_STICKY;
        }
        if (PAUSE.equals(action)) {
            paused = !paused;
            refresh();
        }
        if (RESTART.equals(action)) {
            end();
        }
        if (server == null) {
            begin();
        }
        return START_STICKY;
    }

    @Override
    public void onDestroy() {
        shown = null;
        end();
        work.shutdown();
    }

    private void begin() {
        File home = getFilesDir();
        File logs = new File(home, ".inocode/logs");
        File temporary = new File(home, "tmp");
        logs.mkdirs();
        temporary.mkdirs();
        File log = new File(logs, "server.log");
        if (log.length() > LOG_KEPT) {
            log.renameTo(new File(logs, "server.log.1"));
        }
        // The system lets an app run only the programs that came in its package, from this folder.
        String program = getApplicationInfo().nativeLibraryDir + "/libinocode_server.so";
        ProcessBuilder builder = new ProcessBuilder(program, "serve")
                .directory(home)
                .redirectError(ProcessBuilder.Redirect.appendTo(log));
        builder.environment().put("HOME", home.getPath());
        builder.environment().put("TMPDIR", temporary.getPath());
        builder.environment().put("INOCODE_PHONE", "1");
        Process started;
        try {
            started = builder.start();
        } catch (IOException error) {
            android.util.Log.e("inocode", "the server cannot be started", error);
            stopSelf();
            return;
        }
        server = started;
        long since = SystemClock.elapsedRealtime();
        new Thread(() -> serve(started, since), "bridge").start();
    }

    private void end() {
        Process ending = server;
        server = null;
        busy(false);
        waiting(0);
        if (ending != null) {
            ending.destroy();
            try {
                ending.waitFor();
            } catch (InterruptedException interrupted) {
                Thread.currentThread().interrupt();
            }
        }
    }

    private void serve(Process process, long since) {
        try (BufferedReader asked = new BufferedReader(
                new InputStreamReader(process.getInputStream(), StandardCharsets.UTF_8))) {
            OutputStream out = process.getOutputStream();
            for (String line = asked.readLine(); line != null; line = asked.readLine()) {
                String request = line;
                long until = SystemClock.elapsedRealtime() + WAITED;
                work.execute(() -> answer(request, until, out));
            }
        } catch (IOException ended) {
            // The server is gone, as below.
        }
        main.post(() -> {
            if (server != process) {
                return;
            }
            server = null;
            busy(false);
            waiting(0);
            if (SystemClock.elapsedRealtime() - since > LIVED) {
                begin();
            } else {
                stopSelf();
            }
        });
    }

    private void answer(String line, long until, OutputStream out) {
        JSONObject answer = new JSONObject();
        try {
            JSONObject request = new JSONObject(line);
            answer.put("id", request.getLong("id"));
            try {
                JSONObject params = request.optJSONObject("params");
                Object result = run(request.getString("op"),
                        params == null ? new JSONObject() : params, until);
                answer.put("result", result == null ? JSONObject.NULL : result);
            } catch (Exception error) {
                String why = error.getMessage();
                answer.put("error", why == null ? error.toString() : why);
            }
            byte[] bytes = (answer + "\n").getBytes(StandardCharsets.UTF_8);
            synchronized (out) {
                out.write(bytes);
                out.flush();
            }
        } catch (JSONException | IOException error) {
            android.util.Log.w("inocode", "an answer did not reach the server", error);
        }
    }

    private Object run(String op, JSONObject params, long until) throws Exception {
        switch (op) {
            case "secret_get":
                return Secrets.get(this, params.getString("user"));
            case "secret_set":
                Secrets.set(this, params.getString("user"), params.getString("secret"));
                return null;
            case "secret_delete":
                Secrets.delete(this, params.getString("user"));
                return null;
            case "tailnet":
                return Network.tailnet();
            case "busy":
                busy(params.getInt("threads") > 0);
                return null;
            case "waiting":
                int threads = params.getInt("threads");
                main.post(() -> waiting(threads));
                return null;
            case "app":
                return Apps.find(this, params.getString("name"));
            case "screen":
                return ScreenService.run(this, params, until);
            default:
                throw new IllegalArgumentException("the app does not know " + op);
        }
    }

    /** Keeps the processor on while a turn runs and the screen is off. */
    private synchronized void busy(boolean on) {
        if (awake == null) {
            awake = getSystemService(PowerManager.class)
                    .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "inocode:turn");
            awake.setReferenceCounted(false);
        }
        if (on) {
            awake.acquire(LONGEST_TURN);
        } else if (awake.isHeld()) {
            awake.release();
        }
    }

    private void waiting(int threads) {
        main.removeCallbacks(tell);
        if (threads == 0) {
            getSystemService(NotificationManager.class).cancel(WAITING_ID);
        } else if (threads > waits) {
            tell();
        }
        waits = threads;
    }

    /** Tells the person that an answer of theirs is waited for, once the window is not in front. */
    private void tell() {
        if (windowInFront()) {
            main.postDelayed(tell, LOOKING);
            return;
        }
        getSystemService(NotificationManager.class).notify(WAITING_ID, new Notification.Builder(this, WAITING)
                .setSmallIcon(R.drawable.notice)
                .setContentTitle(getString(R.string.waiting))
                .setContentIntent(window())
                .setAutoCancel(true)
                .build());
    }

    private boolean windowInFront() {
        for (ActivityManager.RunningAppProcessInfo process
                : getSystemService(ActivityManager.class).getRunningAppProcesses()) {
            if (process.processName.equals(getPackageName())) {
                return process.importance
                        == ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND;
            }
        }
        return false;
    }

    private PendingIntent window() {
        Intent open = getPackageManager().getLaunchIntentForPackage(getPackageName());
        return PendingIntent.getActivity(this, 0, open, PendingIntent.FLAG_IMMUTABLE);
    }

    private Notification running() {
        Notification.Builder notice = new Notification.Builder(this, RUNNING)
                .setSmallIcon(R.drawable.notice)
                .setContentTitle(getString(R.string.running))
                .setContentIntent(window())
                .setOngoing(true)
                .addAction(action(STOP, R.string.stop));
        if (ScreenService.on()) {
            notice.addAction(action(PAUSE, paused ? R.string.resume_screen : R.string.pause_screen));
        }
        return notice.build();
    }

    private Notification.Action action(String name, int title) {
        Intent intent = new Intent(this, ServerService.class).setAction(name);
        PendingIntent pending =
                PendingIntent.getService(this, 0, intent, PendingIntent.FLAG_IMMUTABLE);
        return new Notification.Action.Builder(null, getString(title), pending).build();
    }
}
