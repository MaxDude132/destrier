// Push notifications of an Android app, through Firebase Cloud Messaging
// (`ask_push`, `App.on_push`): compiled only into apps bundled with
// `google_services` in `[bundle.android]`, with Firebase's libraries.
//
// The `push` module sends Android phones data messages, with what shows in
// `destrier_title` and `destrier_body` among the data: so this service
// hears of every message, whether the app is in front (the program gets it
// and nothing shows, as on iOS), elsewhere (it shows it; a tap opens the
// app, whose program then gets it, title and body included), or not
// running at all (Android starts the app's process for it).
package org.destrier.app;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import com.google.android.gms.tasks.OnCompleteListener;
import com.google.android.gms.tasks.Task;
import com.google.firebase.messaging.FirebaseMessaging;
import com.google.firebase.messaging.FirebaseMessagingService;
import com.google.firebase.messaging.RemoteMessage;
import java.util.Map;
import org.json.JSONException;
import org.json.JSONObject;

public class DestrierPush extends FirebaseMessagingService {
    private static final String TITLE = "destrier_title";
    private static final String BODY = "destrier_body";
    private static final String GROUP = "destrier_group";
    private static final String BADGE = "destrier_badge";

    // Answers `ask_push` number `ticket` with the token, "google:" before
    // it (the `push` module's way to know the service).
    public static void token(final int ticket) {
        Task<String> asked;
        try {
            asked = FirebaseMessaging.getInstance().getToken();
        } catch (IllegalStateException error) {
            DestrierActivity.nativePushToken(ticket, "0\nunavailable\nFirebase did not start: "
                + error.getMessage());
            return;
        }
        asked.addOnCompleteListener(new OnCompleteListener<String>() {
            @Override
            public void onComplete(Task<String> task) {
                if (task.isSuccessful() && task.getResult() != null) {
                    DestrierActivity.nativePushToken(ticket, "1\ngoogle:" + task.getResult());
                    return;
                }
                Exception problem = task.getException();
                String message = problem != null ? String.valueOf(problem.getMessage()) : "no token";
                // Without Google Play services (some phones, emulators
                // without Google's apps), there is no Firebase.
                boolean missing = message.contains("SERVICE_NOT_AVAILABLE")
                    || message.contains("MISSING_INSTANCEID_SERVICE");
                DestrierActivity.nativePushToken(
                    ticket, (missing ? "0\nunavailable\n" : "0\nfailed\n") + message);
            }
        });
    }

    @Override
    public void onMessageReceived(RemoteMessage message) {
        Map<String, String> data = message.getData();
        String title = data.get(TITLE);
        String body = data.get(BODY);
        String json;
        try {
            JSONObject fields = new JSONObject();
            for (Map.Entry<String, String> each : data.entrySet()) {
                if (!each.getKey().startsWith("destrier_")) {
                    fields.put(each.getKey(), each.getValue());
                }
            }
            JSONObject push = new JSONObject();
            push.put("title", title != null ? title : "");
            push.put("body", body != null ? body : "");
            push.put("data", fields);
            json = push.toString();
        } catch (JSONException error) {
            return;
        }
        boolean shows = (title != null && !title.isEmpty()) || (body != null && !body.isEmpty());
        if (DestrierActivity.running && (DestrierActivity.inFront || !shows)) {
            DestrierActivity.nativePush(false, json);
        } else if (shows) {
            show(this, message, title, body, json);
        }
    }

    @Override
    public void onNewToken(String token) {
        // The program asks for the token as it starts (`ask_push`).
    }

    private static void show(Context context, RemoteMessage message, String title, String body,
                             String json) {
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        if (manager == null) {
            return;
        }
        CharSequence name = context.getApplicationInfo().loadLabel(context.getPackageManager());
        manager.createNotificationChannel(new NotificationChannel(
            DestrierAlarms.CHANNEL, name, NotificationManager.IMPORTANCE_DEFAULT));
        Intent open = new Intent(context, DestrierActivity.class)
            .putExtra(DestrierActivity.PUSHED, json)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        String id = message.getMessageId() != null ? message.getMessageId() : String.valueOf(json.hashCode());
        String group = message.getData().get(GROUP);
        String tag = group != null ? "push " + group : "push " + id;
        int icon = context.getApplicationInfo().icon;
        Notification.Builder builder = new Notification.Builder(context, DestrierAlarms.CHANNEL)
            .setSmallIcon(icon != 0 ? icon : android.R.drawable.ic_dialog_info)
            .setContentTitle(title)
            .setContentText(body)
            .setStyle(new Notification.BigTextStyle().bigText(body))
            .setAutoCancel(true)
            .setContentIntent(PendingIntent.getActivity(context, tag.hashCode(), open,
                PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE));
        String badge = message.getData().get(BADGE);
        if (badge != null) {
            try {
                builder.setNumber(Integer.parseInt(badge));
            } catch (NumberFormatException error) {
                // Not a number: no badge.
            }
        }
        manager.notify(tag, 0, builder.build());
    }
}
