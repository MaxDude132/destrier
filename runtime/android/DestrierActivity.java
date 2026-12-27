// The activity of an Android app made by `dst bundle --target android`
// (src/android_bundle.rs): SDL's own, which loads the program (libmain.so),
// with what Destrier's apps add on phones (runtime/graphics.c):
//
// - the back button or gesture given to the app (`App.on_back`) while it
//   asks for it, as predictive back wants (an OnBackInvokedCallback from
//   Android 13, onBackPressed before);
// - the app's `on_hide` done before the activity pauses (Android may end a
//   paused app at any time), for up to two seconds;
// - the surface the program draws on told as it comes and goes
//   (createSDLSurface): Android has it back once the program is done with it;
// - local notifications (`notify_at`), through DestrierAlarms, and the
//   permission to show them (Android 13 and later ask the person);
// - haptics (`haptic`), the share sheet (`share`, its files lent through
//   DestrierFiles) and secrets (`save_secret`, through DestrierSecrets);
// - where the phone is (`position`, with the location permission when the
//   app declares it) and photos (`take_photo` with the camera app,
//   `pick_photo` with the system's photo picker).
package org.destrier.app;

import android.Manifest;
import android.app.NotificationManager;
import android.content.ClipData;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.location.Location;
import android.location.LocationListener;
import android.location.LocationManager;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.os.Handler;
import android.os.Looper;
import android.provider.MediaStore;
import android.provider.OpenableColumns;
import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import android.view.HapticFeedbackConstants;
import android.view.SurfaceHolder;
import android.view.View;
import java.util.ArrayList;
import android.window.OnBackInvokedCallback;
import android.window.OnBackInvokedDispatcher;
import org.libsdl.app.SDLActivity;
import org.libsdl.app.SDLSurface;

public class DestrierActivity extends SDLActivity {
    private static final int NOTIFICATIONS_ASKED = 0x5e57;
    private static final int LOCATION_ASKED = 0x5e58;
    private static final int PHOTO_CHOSEN = 0x5e59;
    private static final int PUSH_ASKED = 0x5e5a;

    // The program's side (runtime/graphics.c).
    static native void nativeBack();
    static native void nativeSurface(boolean there);
    static native long nativeHiddenTicket();
    static native void nativeWaitHidden(long ticket, int milliseconds);
    static native void nativeNotificationsAnswer(int ticket, boolean allowed);
    static native void nativePosition(int ticket, String text);
    static native void nativePhoto(int ticket, String head, byte[] bytes);
    static native void nativePushToken(int ticket, String text);
    static native void nativePush(boolean opened, String json);

    // Whether the program runs (its library loaded, the activity there),
    // and whether the app is in front: notifications from the app's server
    // go to it then (DestrierPush), or show.
    static volatile boolean running = false;
    static volatile boolean inFront = false;
    // The extra of the intent a notification's tap opens the app with.
    static final String PUSHED = "org.destrier.app.PUSHED";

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
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        try {
            nativeHiddenTicket();
            running = true;
        } catch (UnsatisfiedLinkError error) {
            // The program did not load.
        }
        opened(getIntent());
    }

    // SDL's surface, telling the program when Android gives and takes it.
    // It does so on this thread while the program draws on its own, and SDL
    // drops a pause followed by a resume while the program is busy.
    @Override
    protected SDLSurface createSDLSurface(Context context) {
        return new SDLSurface(context) {
            @Override
            public void surfaceCreated(SurfaceHolder holder) {
                super.surfaceCreated(holder);
                tell(true);
            }

            @Override
            public void surfaceDestroyed(SurfaceHolder holder) {
                tell(false);
                super.surfaceDestroyed(holder);
            }

            private void tell(boolean there) {
                try {
                    nativeSurface(there);
                } catch (UnsatisfiedLinkError error) {
                    // The program did not load: nothing draws.
                }
            }
        };
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        opened(intent);
    }

    // A notification from the app's server, tapped, opened the app: the
    // program hears of it (once).
    private void opened(Intent intent) {
        String json = intent != null ? intent.getStringExtra(PUSHED) : null;
        if (json != null && running) {
            intent.removeExtra(PUSHED);
            nativePush(true, json);
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        inFront = true;
    }

    @Override
    protected void onDestroy() {
        running = false;
        super.onDestroy();
    }

    @Override
    protected void onPause() {
        inFront = false;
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

    // ----- Push notifications (called by the program's thread) ---

    // `ask_push`: the token of Firebase Cloud Messaging, from DestrierPush,
    // which the app has when it was bundled with `google_services`. Android
    // 13 and later ask the person to allow notifications first; the token
    // comes either way (notifications that show nothing still come).
    public void askPush(final int ticket) {
        runOnUiThread(new Runnable() {
            @Override
            public void run() {
                if (Build.VERSION.SDK_INT >= 33
                    && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
                        != PackageManager.PERMISSION_GRANTED
                    && askedTicket < 0) {
                    requestPermissions(
                        new String[] {Manifest.permission.POST_NOTIFICATIONS}, PUSH_ASKED);
                }
                try {
                    Class.forName("org.destrier.app.DestrierPush")
                        .getMethod("token", int.class)
                        .invoke(null, ticket);
                } catch (ClassNotFoundException error) {
                    nativePushToken(ticket, "0\nunavailable\nthe app was bundled without "
                        + "Firebase: add google_services to [bundle.android]");
                } catch (ReflectiveOperationException error) {
                    nativePushToken(ticket, "0\nfailed\n" + error.getCause());
                }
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

    // ----- Where the phone is (`position`) ----------------------------

    // The asks waiting for the person's answer, each "ticket precise".
    private final java.util.ArrayList<int[]> positionsAsked = new java.util.ArrayList<>();

    private boolean declares(String permission) {
        try {
            PackageInfo info = getPackageManager()
                .getPackageInfo(getPackageName(), PackageManager.GET_PERMISSIONS);
            if (info.requestedPermissions != null) {
                for (String each : info.requestedPermissions) {
                    if (each.equals(permission)) {
                        return true;
                    }
                }
            }
        } catch (PackageManager.NameNotFoundException missing) {
            // The app itself: always found.
        }
        return false;
    }

    private boolean allowed(String permission) {
        return checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED;
    }

    // Answers `ticket` with where the phone is, asking the person first
    // when the app may know it and has not been allowed yet.
    public void requestPosition(final int ticket, final boolean precise) {
        runOnUiThread(new Runnable() {
            @Override
            public void run() {
                if (!declares(Manifest.permission.ACCESS_COARSE_LOCATION)) {
                    nativePosition(ticket, "0\ndenied\nthe app gives no reason to know where "
                        + "the phone is: add `location_reason` to `[bundle]`");
                    return;
                }
                if (allowed(Manifest.permission.ACCESS_COARSE_LOCATION)) {
                    locate(ticket, precise);
                    return;
                }
                positionsAsked.add(new int[] {ticket, precise ? 1 : 0});
                if (positionsAsked.size() == 1) {
                    requestPermissions(new String[] {
                        Manifest.permission.ACCESS_FINE_LOCATION,
                        Manifest.permission.ACCESS_COARSE_LOCATION}, LOCATION_ASKED);
                }
            }
        });
    }

    // On the main thread, once allowed: the provider's current location,
    // within 30 seconds (a recent one, of the last minute, when there is).
    private void locate(final int ticket, boolean precise) {
        final LocationManager manager = getSystemService(LocationManager.class);
        if (manager == null || !manager.isLocationEnabled()) {
            nativePosition(ticket, "0\nunavailable\nlocation is turned off on this phone");
            return;
        }
        boolean fine = precise && allowed(Manifest.permission.ACCESS_FINE_LOCATION);
        String provider = null;
        if (fine && manager.isProviderEnabled(LocationManager.GPS_PROVIDER)) {
            provider = LocationManager.GPS_PROVIDER;
        } else if (manager.isProviderEnabled(LocationManager.NETWORK_PROVIDER)) {
            provider = LocationManager.NETWORK_PROVIDER;
        } else if (manager.isProviderEnabled(LocationManager.GPS_PROVIDER)) {
            provider = LocationManager.GPS_PROVIDER;
        }
        if (provider == null) {
            nativePosition(ticket, "0\nunavailable\nno location provider is turned on");
            return;
        }
        try {
            Location last = manager.getLastKnownLocation(provider);
            if (last != null && System.currentTimeMillis() - last.getTime() < 60 * 1000L) {
                nativePosition(ticket, located(last));
                return;
            }
        } catch (SecurityException refused) {
            nativePosition(ticket, "0\ndenied\n" + refused.getMessage());
            return;
        }
        final boolean[] answered = {false};
        final Handler handler = new Handler(Looper.getMainLooper());
        final CancellationSignal cancel = new CancellationSignal();
        final LocationListener listener = new LocationListener() {
            @Override
            public void onLocationChanged(Location location) {
                if (!answered[0]) {
                    answered[0] = true;
                    nativePosition(ticket, located(location));
                }
            }

            @Override
            public void onStatusChanged(String name, int status, Bundle extras) {}

            @Override
            public void onProviderEnabled(String name) {}

            @Override
            public void onProviderDisabled(String name) {}
        };
        handler.postDelayed(new Runnable() {
            @Override
            public void run() {
                if (!answered[0]) {
                    answered[0] = true;
                    cancel.cancel();
                    manager.removeUpdates(listener);
                    nativePosition(ticket, "0\nfailed\nno position found in 30 seconds");
                }
            }
        }, 30000);
        try {
            if (Build.VERSION.SDK_INT >= 30) {
                manager.getCurrentLocation(provider, cancel, getMainExecutor(),
                    new java.util.function.Consumer<Location>() {
                        @Override
                        public void accept(Location location) {
                            if (location != null) {
                                listener.onLocationChanged(location);
                            }
                        }
                    });
            } else {
                manager.requestSingleUpdate(provider, listener, Looper.getMainLooper());
            }
        } catch (SecurityException refused) {
            answered[0] = true;
            nativePosition(ticket, "0\ndenied\n" + refused.getMessage());
        }
    }

    private static String located(Location location) {
        String altitude = location.hasAltitude() ? "" + location.getAltitude() : "";
        float accuracy = location.hasAccuracy() ? location.getAccuracy() : 0;
        return "1\n" + location.getLatitude() + "\n" + location.getLongitude() + "\n" + accuracy
            + "\n" + altitude + "\n" + location.getTime();
    }

    // ----- Photos (`take_photo`, `pick_photo`) -------------------------

    // The photo asked for (-1: none), and where the camera writes it.
    private int photoTicket = -1;
    private Uri photoTaken = null;

    public void choosePhoto(final int ticket, final boolean camera) {
        runOnUiThread(new Runnable() {
            @Override
            public void run() {
                if (photoTicket >= 0) {
                    nativePhoto(ticket, "0\nfailed\na photo is being chosen already", null);
                    return;
                }
                Intent asked;
                if (camera) {
                    asked = new Intent(MediaStore.ACTION_IMAGE_CAPTURE);
                    try {
                        photoTaken = DestrierFiles.capture(DestrierActivity.this);
                    } catch (java.io.IOException problem) {
                        nativePhoto(ticket, "0\nfailed\n" + problem.getMessage(), null);
                        return;
                    }
                    asked.putExtra(MediaStore.EXTRA_OUTPUT, photoTaken);
                    asked.setClipData(ClipData.newRawUri("photo", photoTaken));
                    asked.addFlags(Intent.FLAG_GRANT_WRITE_URI_PERMISSION
                        | Intent.FLAG_GRANT_READ_URI_PERMISSION);
                } else if (Build.VERSION.SDK_INT >= 33
                    || (Build.VERSION.SDK_INT >= 30
                        && android.os.ext.SdkExtensions.getExtensionVersion(30) >= 2)) {
                    // The system's photo picker: no permission needed.
                    asked = new Intent(MediaStore.ACTION_PICK_IMAGES);
                } else {
                    asked = new Intent(Intent.ACTION_GET_CONTENT);
                    asked.setType("image/*");
                    asked.addCategory(Intent.CATEGORY_OPENABLE);
                }
                photoTicket = ticket;
                try {
                    startActivityForResult(asked, PHOTO_CHOSEN);
                } catch (android.content.ActivityNotFoundException missing) {
                    photoTicket = -1;
                    nativePhoto(ticket, camera ? "0\nunavailable\nthis phone has no camera app"
                        : "0\nunavailable\nthis phone has no photo picker", null);
                }
            }
        });
    }

    @Override
    protected void onActivityResult(int code, int result, Intent data) {
        if (code != PHOTO_CHOSEN) {
            super.onActivityResult(code, result, data);
            return;
        }
        final int ticket = photoTicket;
        photoTicket = -1;
        final Uri taken = photoTaken;
        photoTaken = null;
        if (ticket < 0) {
            return;
        }
        if (result != RESULT_OK) {
            nativePhoto(ticket, "2", null);
            return;
        }
        final Uri chosen = taken != null ? taken : data == null ? null : data.getData();
        if (chosen == null) {
            nativePhoto(ticket, "2", null);
            return;
        }
        // Read off the main thread: a photo can be large.
        new Thread(new Runnable() {
            @Override
            public void run() {
                readPhoto(ticket, chosen, taken != null);
            }
        }).start();
    }

    private void readPhoto(int ticket, Uri chosen, boolean camera) {
        try (InputStream in = getContentResolver().openInputStream(chosen)) {
            if (in == null) {
                nativePhoto(ticket, "0\nfailed\nthe photo could not be opened", null);
                return;
            }
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] buffer = new byte[65536];
            int read;
            while ((read = in.read(buffer)) > 0) {
                out.write(buffer, 0, read);
            }
            byte[] bytes = out.toByteArray();
            if (bytes.length == 0) {
                // The camera app gave up without saying so.
                nativePhoto(ticket, "2", null);
                return;
            }
            String kind = camera ? "image/jpeg" : getContentResolver().getType(chosen);
            String name = camera ? "photo.jpg" : null;
            if (!camera) {
                try (Cursor cursor = getContentResolver().query(chosen,
                         new String[] {OpenableColumns.DISPLAY_NAME}, null, null, null)) {
                    if (cursor != null && cursor.moveToFirst()) {
                        name = cursor.getString(0);
                    }
                } catch (Exception ignored) {
                    // A provider without names.
                }
            }
            if (name == null) {
                name = "photo";
            }
            nativePhoto(ticket, "1\n" + (kind == null ? "" : kind) + "\n" + name.replace('\n', ' '),
                bytes);
        } catch (Exception problem) {
            nativePhoto(ticket, "0\nfailed\n" + problem.getMessage(), null);
        } finally {
            if (camera) {
                DestrierFiles.forgetCapture(this, chosen);
            }
        }
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] permissions, int[] results) {
        if (code == LOCATION_ASKED) {
            java.util.ArrayList<int[]> asked = new java.util.ArrayList<>(positionsAsked);
            positionsAsked.clear();
            for (int[] each : asked) {
                if (allowed(Manifest.permission.ACCESS_COARSE_LOCATION)) {
                    locate(each[0], each[1] == 1);
                } else {
                    nativePosition(each[0], "0\ndenied\nthe person did not allow the app to "
                        + "know where the phone is");
                }
            }
            return;
        }
        if (code == PUSH_ASKED) {
            return;
        }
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
