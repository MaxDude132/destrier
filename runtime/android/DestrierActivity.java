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
//   permission to show them (Android 13 and later ask the person).
package org.destrier.app;

import android.Manifest;
import android.app.NotificationManager;
import android.content.pm.PackageManager;
import android.os.Build;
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
