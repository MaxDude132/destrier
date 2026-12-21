// Secrets of an Android app (`save_secret`): each value is encrypted with
// AES-GCM by a key of the Android Keystore, made for the app the first time
// and never leaving the phone's secure hardware (where it has some), and
// kept encrypted in the app's preferences.
package org.destrier.app;

import android.content.Context;
import android.content.SharedPreferences;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;
import java.nio.charset.StandardCharsets;
import java.security.KeyStore;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

final class DestrierSecrets {
    private static final String KEPT = "destrier-secrets";
    private static final String KEY = "destrier-secrets";
    private static final String STORE = "AndroidKeyStore";

    private DestrierSecrets() {}

    private static SharedPreferences kept(Context context) {
        return context.getSharedPreferences(KEPT, Context.MODE_PRIVATE);
    }

    private static SecretKey key() throws Exception {
        KeyStore store = KeyStore.getInstance(STORE);
        store.load(null);
        if (store.containsAlias(KEY)) {
            return ((KeyStore.SecretKeyEntry) store.getEntry(KEY, null)).getSecretKey();
        }
        KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, STORE);
        generator.init(
            new KeyGenParameterSpec.Builder(
                    KEY, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build());
        return generator.generateKey();
    }

    // The value encrypted: the nonce (12 bytes), then the ciphertext and its
    // tag, in base64. The key's name is the associated data, so that a
    // value cannot be moved under another key.
    static void save(Context context, String name, String value) {
        try {
            Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
            cipher.init(Cipher.ENCRYPT_MODE, key());
            cipher.updateAAD(name.getBytes(StandardCharsets.UTF_8));
            byte[] sealed = cipher.doFinal(value.getBytes(StandardCharsets.UTF_8));
            byte[] nonce = cipher.getIV();
            byte[] both = new byte[nonce.length + sealed.length];
            System.arraycopy(nonce, 0, both, 0, nonce.length);
            System.arraycopy(sealed, 0, both, nonce.length, sealed.length);
            kept(context).edit().putString(name, Base64.encodeToString(both, Base64.NO_WRAP)).commit();
        } catch (Exception problem) {
            android.util.Log.e("Destrier", "cannot keep a secret", problem);
        }
    }

    // The value kept under `name`, or null (none, or it cannot be read: the
    // key was lost, as when the app's data was restored on another phone).
    static String load(Context context, String name) {
        String text = kept(context).getString(name, null);
        if (text == null) {
            return null;
        }
        try {
            byte[] both = Base64.decode(text, Base64.NO_WRAP);
            Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
            cipher.init(Cipher.DECRYPT_MODE, key(), new GCMParameterSpec(128, both, 0, 12));
            cipher.updateAAD(name.getBytes(StandardCharsets.UTF_8));
            byte[] open = cipher.doFinal(both, 12, both.length - 12);
            return new String(open, StandardCharsets.UTF_8);
        } catch (Exception problem) {
            android.util.Log.e("Destrier", "cannot read a secret", problem);
            return null;
        }
    }

    static void remove(Context context, String name) {
        kept(context).edit().remove(name).commit();
    }
}
