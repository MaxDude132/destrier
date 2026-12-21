// The activity of an Android app made by `dst bundle --target android`
// (src/android_bundle.rs): SDL's own, which loads the program (libmain.so),
// with what Destrier's apps add on phones (runtime/graphics.c):
//
// - the back button or gesture given to the app (`App.on_back`) while it
//   asks for it, as predictive back wants (an OnBackInvokedCallback from
//   Android 13, onBackPressed before);
// - the app's `on_hide` done before the activity pauses (Android may end a
//   paused app at any time), for up to two seconds;
// - local notifications (`notify_at`), through DestrierAlarms, and the
//   permission to show them (Android 13 and later ask the person);
// - haptics (`haptic`), the share sheet (`share`, its files lent through
//   DestrierFiles) and secrets (`save_secret`, through DestrierSecrets).
package org.destrier.app;

import android.Manifest;
import android.app.NotificationManager;
import android.content.ClipData;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.net.Uri;
import android.os.Build;
import android.view.HapticFeedbackConstants;
import android.view.View;
import java.util.ArrayList;
import android.window.OnBackInvokedCallback;
import android.window.OnBackInvokedDispatcher;
import org.libsdl.app.SDLActivity;

public class DestrierActivity extends SDLActivity {
    private static final int NOTIFICATIONS_ASKED = 0x5e57;

    // The program's side (runtime/graphics.c).
    static native void nativeBack();
    static native long nativeHiddenTicket();
    static native void nativeWaitHidden(long ticket, int milliseconds);
    static native void nativeNotificationsAnswer(int ticket, boolean allowed);

    private volatile boolean backWanted = false;
    private Object backCallback = null;
    private int askedTicket = -1;

    // Whether back goes to the app (called by the program's thread).
    public void setBackWanted(final boolean wanted) {
        runOnUiThread(new Runnable() {
            @Override
            public void run() {
                backWanted = wanted;
                if (Build.VERSION.SDK_INT >= 33) {
                    registerBack(wanted);
                }
            }
        });
    }

    private void registerBack(boolean wanted) {
        OnBackInvokedDispatcher dispatcher = getOnBackInvokedDispatcher();
        if (wanted && backCallback == null) {
            OnBackInvokedCallback callback = new OnBackInvokedCallback() {
                @Override
                public void onBackInvoked() {
                    back();
                }
            };
            dispatcher.registerOnBackInvokedCallback(
                OnBackInvokedDispatcher.PRIORITY_DEFAULT, callback);
            backCallback = callback;
        } else if (!wanted && backCallback != null) {
            dispatcher.unregisterOnBackInvokedCallback((OnBackInvokedCallback) backCallback);
            backCallback = null;
        }
    }

    private void back() {
        try {
            nativeBack();
        } catch (UnsatisfiedLinkError error) {
            finish();
        }
    }

    @Override
    public void onBackPressed() {
        if (backWanted) {
            back();
        } else {
            super.onBackPressed();
        }
    }

    @Override
    protected void onPause() {
        long ticket = -1;
        try {
            ticket = nativeHiddenTicket();
        } catch (UnsatisfiedLinkError error) {
            // The program did not load: there is nothing to wait for.
        }
        super.onPause();
        if (ticket >= 0) {
            nativeWaitHidden(ticket, 2000);
        }
    }

    // ----- Notifications (`notify_at`, called by the program's thread) ---

    public void scheduleNotification(String id, long atMilliseconds, String title, String body) {
        DestrierAlarms.schedule(this, id, atMilliseconds, title, body);
    }

    public void cancelNotification(String id) {
        DestrierAlarms.cancel(this, id);
    }

    public boolean notificationsAllowed() {
        NotificationManager manager = getSystemService(NotificationManager.class);
        if (manager != null && !manager.areNotificationsEnabled()) {
            return false;
        }
        return Build.VERSION.SDK_INT < 33
            || checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
                == PackageManager.PERMISSION_GRANTED;
    }

    // Asks the person, when Android asks apps to, then answers `ticket`.
    public void askNotifications(final int ticket) {
        runOnUiThread(new Runnable() {
            @Override
            public void run() {
                if (Build.VERSION.SDK_INT < 33
                    || checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
                        == PackageManager.PERMISSION_GRANTED
                    || askedTicket >= 0) {
                    nativeNotificationsAnswer(ticket, notificationsAllowed());
                    return;
                }
                askedTicket = ticket;
                requestPermissions(
                    new String[] {Manifest.permission.POST_NOTIFICATIONS}, NOTIFICATIONS_ASKED);
            }
        });
    }

    // ----- Haptics, sharing, secrets (called by the program's thread) ---

    // `haptic`: the closest of Android's haptic feedbacks to `feel`, on the
    // app's view (CONFIRM and REJECT from Android 11).
    public void haptic(final String feel) {
        runOnUiThread(new Runnable() {
            @Override
            public void run() {
                int constant;
                switch (feel) {
                    case "selection":
                        constant = HapticFeedbackConstants.CLOCK_TICK;
                        break;
                    case "medium":
                        constant = HapticFeedbackConstants.CONTEXT_CLICK;
                        break;
                    case "heavy":
                    case "warning":
                        constant = HapticFeedbackConstants.LONG_PRESS;
                        break;
                    case "success":
                        constant = Build.VERSION.SDK_INT >= 30
                            ? HapticFeedbackConstants.CONFIRM
                            : HapticFeedbackConstants.VIRTUAL_KEY;
                        break;
                    case "failure":
                        constant = Build.VERSION.SDK_INT >= 30
                            ? HapticFeedbackConstants.REJECT
                            : HapticFeedbackConstants.LONG_PRESS;
                        break;
                    default:
                        constant = HapticFeedbackConstants.VIRTUAL_KEY;
                        break;
                }
                View view = getWindow().getDecorView();
                view.performHapticFeedback(constant);
            }
        });
    }

    // `share`: the system's share sheet with `text`, `title` (the subject)
    // and the files, lent to the app chosen.
    public void share(final String title, final String text, String[] names, String[] kinds,
                      byte[][] contents) {
        final ArrayList<Uri> files = new ArrayList<>();
        String kind = null;
        long share = System.currentTimeMillis();
        for (int index = 0; index < names.length; index++) {
            try {
                files.add(DestrierFiles.keep(this, share, names[index], contents[index]));
            } catch (java.io.IOException problem) {
                android.util.Log.e("Destrier", "cannot share " + names[index], problem);
                continue;
            }
            // One kind for them all: the same, else what they share.
            if (kind == null) {
                kind = kinds[index];
            } else if (!kind.equals(kinds[index])) {
                String first = kind.split("/")[0];
                kind = first.equals(kinds[index].split("/")[0]) ? first + "/*" : "*/*";
            }
        }
        final String type = kind == null ? "text/plain" : kind;
        runOnUiThread(new Runnable() {
            @Override
            public void run() {
                Intent sent = new Intent(files.size() > 1 ? Intent.ACTION_SEND_MULTIPLE : Intent.ACTION_SEND);
                sent.setType(type);
                if (!text.isEmpty()) {
                    sent.putExtra(Intent.EXTRA_TEXT, text);
                }
                if (!title.isEmpty()) {
                    sent.putExtra(Intent.EXTRA_SUBJECT, title);
                    sent.putExtra(Intent.EXTRA_TITLE, title);
                }
                if (files.size() == 1) {
                    sent.putExtra(Intent.EXTRA_STREAM, files.get(0));
                } else if (files.size() > 1) {
                    sent.putParcelableArrayListExtra(Intent.EXTRA_STREAM, files);
                }
                if (!files.isEmpty()) {
                    // The files lent to the app chosen (and shown in the sheet).
                    ClipData clip = ClipData.newRawUri(title, files.get(0));
                    for (int index = 1; index < files.size(); index++) {
                        clip.addItem(new ClipData.Item(files.get(index)));
                    }
                    sent.setClipData(clip);
                    sent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
                }
                Intent chooser = Intent.createChooser(sent, title.isEmpty() ? null : title);
                try {
                    startActivity(chooser);
                } catch (android.content.ActivityNotFoundException problem) {
                    android.util.Log.e("Destrier", "nothing to share with", problem);
                }
            }
        });
    }

    public void saveSecret(String key, String value) {
        DestrierSecrets.save(this, key, value);
    }

    public String loadSecret(String key) {
        return DestrierSecrets.load(this, key);
    }

    public void removeSecret(String key) {
        DestrierSecrets.remove(this, key);
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] permissions, int[] results) {
        if (code != NOTIFICATIONS_ASKED) {
            super.onRequestPermissionsResult(code, permissions, results);
            return;
        }
        int ticket = askedTicket;
        askedTicket = -1;
        if (ticket >= 0) {
            nativeNotificationsAnswer(ticket, notificationsAllowed());
        }
    }
}
