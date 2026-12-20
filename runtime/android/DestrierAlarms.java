// Local notifications of an Android app (`notify_at`): each is kept in the
// app's preferences and set as an alarm; the alarm (or the phone starting
// again, which forgets alarms) brings this receiver, which shows it.
package org.destrier.app;

import android.app.AlarmManager;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.net.Uri;
import java.util.Map;

public class DestrierAlarms extends BroadcastReceiver {
    private static final String KEPT = "destrier-notifications";
    private static final String CHANNEL = "destrier";

    static void schedule(Context context, String id, long at, String title, String body) {
        kept(context).edit().putString(id, at + "\n" + title + "\n" + body).apply();
        arm(context, id, at);
    }

    static void cancel(Context context, String id) {
        kept(context).edit().remove(id).apply();
        AlarmManager alarms = context.getSystemService(AlarmManager.class);
        if (alarms != null) {
            alarms.cancel(alarm(context, id));
        }
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        if (manager != null) {
            manager.cancel(id, 0);
        }
    }

    private static SharedPreferences kept(Context context) {
        return context.getSharedPreferences(KEPT, Context.MODE_PRIVATE);
    }

    private static PendingIntent alarm(Context context, String id) {
        Intent intent = new Intent(context, DestrierAlarms.class);
        intent.setData(Uri.fromParts("destrier", id, null));
        return PendingIntent.getBroadcast(
            context, 0, intent, PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
    }

    // An inexact alarm (exact ones need a permission Google Play limits):
    // Android may bring it some minutes late to save the battery.
    private static void arm(Context context, String id, long at) {
        AlarmManager alarms = context.getSystemService(AlarmManager.class);
        if (alarms != null) {
            alarms.setAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, at, alarm(context, id));
        }
    }

    @Override
    public void onReceive(Context context, Intent intent) {
        String action = intent.getAction();
        if (Intent.ACTION_BOOT_COMPLETED.equals(action)
            || Intent.ACTION_MY_PACKAGE_REPLACED.equals(action)) {
            for (Map.Entry<String, ?> each : kept(context).getAll().entrySet()) {
                String[] parts = String.valueOf(each.getValue()).split("\n", 3);
                arm(context, each.getKey(), Long.parseLong(parts[0]));
            }
            return;
        }
        Uri data = intent.getData();
        String id = data != null ? data.getSchemeSpecificPart() : null;
        String text = id != null ? kept(context).getString(id, null) : null;
        if (text == null) {
            return;
        }
        kept(context).edit().remove(id).apply();
        String[] parts = text.split("\n", 3);
        show(context, id, parts.length > 1 ? parts[1] : "", parts.length > 2 ? parts[2] : "");
    }

    private static void show(Context context, String id, String title, String body) {
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        if (manager == null) {
            return;
        }
        CharSequence name = context.getApplicationInfo().loadLabel(context.getPackageManager());
        manager.createNotificationChannel(
            new NotificationChannel(CHANNEL, name, NotificationManager.IMPORTANCE_DEFAULT));
        Intent open = context.getPackageManager().getLaunchIntentForPackage(context.getPackageName());
        int icon = context.getApplicationInfo().icon;
        Notification.Builder builder = new Notification.Builder(context, CHANNEL)
            .setSmallIcon(icon != 0 ? icon : android.R.drawable.ic_dialog_info)
            .setContentTitle(title)
            .setContentText(body)
            .setStyle(new Notification.BigTextStyle().bigText(body))
            .setAutoCancel(true);
        if (open != null) {
            builder.setContentIntent(PendingIntent.getActivity(
                context, 0, open, PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE));
        }
        manager.notify(id, 0, builder.build());
    }
}
