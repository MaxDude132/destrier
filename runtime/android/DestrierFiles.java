// The files an Android app shares (`share`), lent to the app the person
// shares them with: they are written under the app's cache, in
// `shared/<n>/<name>`, and this provider gives them out as
// content://<application id>.files/<n>/<name>, read only, to the apps the
// share's intent grants them to. A photo `take_photo` asks the camera app
// for is the one file that may be written: `shared/capture/<n>.jpg`.
package org.destrier.app;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.content.Context;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;
import java.io.File;
import java.io.FileNotFoundException;
import java.io.FileOutputStream;
import java.io.IOException;
import java.net.URLConnection;
import java.util.List;

public class DestrierFiles extends ContentProvider {
    // The shared files' folder.
    static File folder(Context context) {
        return new File(context.getCacheDir(), "shared");
    }

    // Writes `bytes` as a file to share, named `name`, and gives its URI.
    // Each share has a folder of its own (`n`, the time it was made), and
    // shares of more than an hour ago are forgotten.
    static Uri keep(Context context, long share, String name, byte[] bytes) throws IOException {
        File root = folder(context);
        File[] earlier = root.listFiles();
        long now = System.currentTimeMillis();
        if (earlier != null) {
            for (File each : earlier) {
                if (now - each.lastModified() > 3600 * 1000L && !each.getName().equals("" + share)) {
                    remove(each);
                }
            }
        }
        File made = new File(new File(root, "" + share), name);
        made.getParentFile().mkdirs();
        try (FileOutputStream out = new FileOutputStream(made)) {
            out.write(bytes);
        }
        return new Uri.Builder()
            .scheme("content")
            .authority(context.getPackageName() + ".files")
            .appendPath("" + share)
            .appendPath(name)
            .build();
    }

    // A file for the camera app to write a photo in (`take_photo`).
    static Uri capture(Context context) throws IOException {
        File folder = new File(folder(context), "capture");
        folder.mkdirs();
        String name = System.currentTimeMillis() + ".jpg";
        new File(folder, name).createNewFile();
        return new Uri.Builder()
            .scheme("content")
            .authority(context.getPackageName() + ".files")
            .appendPath("capture")
            .appendPath(name)
            .build();
    }

    // The photo the camera wrote, once read.
    static void forgetCapture(Context context, Uri uri) {
        String name = uri.getLastPathSegment();
        if (name != null && !name.contains("/") && !name.contains("..")) {
            new File(new File(folder(context), "capture"), name).delete();
        }
    }

    private static void remove(File file) {
        File[] inside = file.listFiles();
        if (inside != null) {
            for (File each : inside) {
                remove(each);
            }
        }
        file.delete();
    }

    // The file a URI names: only one of the shared files.
    private File file(Uri uri) throws FileNotFoundException {
        List<String> parts = uri.getPathSegments();
        if (parts.size() != 2 || parts.get(0).contains("..") || parts.get(1).contains("..")
            || parts.get(1).contains("/")) {
            throw new FileNotFoundException(uri.toString());
        }
        File found = new File(new File(folder(getContext()), parts.get(0)), parts.get(1));
        if (!found.isFile()) {
            throw new FileNotFoundException(uri.toString());
        }
        return found;
    }

    @Override
    public boolean onCreate() {
        return true;
    }

    @Override
    public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
        if ("r".equals(mode)) {
            return ParcelFileDescriptor.open(file(uri), ParcelFileDescriptor.MODE_READ_ONLY);
        }
        // Only the camera's photo may be written.
        if ("capture".equals(uri.getPathSegments().get(0))) {
            return ParcelFileDescriptor.open(file(uri), ParcelFileDescriptor.parseMode(mode));
        }
        throw new FileNotFoundException("shared files are read only");
    }

    @Override
    public String getType(Uri uri) {
        String name = uri.getLastPathSegment();
        String kind = name == null ? null : URLConnection.guessContentTypeFromName(name);
        return kind != null ? kind : "application/octet-stream";
    }

    // Its name and size, which apps ask before they read a file.
    @Override
    public Cursor query(Uri uri, String[] columns, String selection, String[] arguments,
                        String order) {
        File found;
        try {
            found = file(uri);
        } catch (FileNotFoundException missing) {
            return null;
        }
        if (columns == null) {
            columns = new String[] {OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE};
        }
        MatrixCursor cursor = new MatrixCursor(columns, 1);
        Object[] row = new Object[columns.length];
        for (int index = 0; index < columns.length; index++) {
            if (OpenableColumns.DISPLAY_NAME.equals(columns[index])) {
                row[index] = found.getName();
            } else if (OpenableColumns.SIZE.equals(columns[index])) {
                row[index] = found.length();
            }
        }
        cursor.addRow(row);
        return cursor;
    }

    @Override
    public Uri insert(Uri uri, ContentValues values) {
        throw new UnsupportedOperationException("shared files are read only");
    }

    @Override
    public int delete(Uri uri, String selection, String[] arguments) {
        throw new UnsupportedOperationException("shared files are read only");
    }

    @Override
    public int update(Uri uri, ContentValues values, String selection, String[] arguments) {
        throw new UnsupportedOperationException("shared files are read only");
    }
}
