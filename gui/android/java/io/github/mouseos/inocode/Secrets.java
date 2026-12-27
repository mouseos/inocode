package io.github.mouseos.inocode;

import android.content.Context;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.StandardCopyOption;
import java.security.GeneralSecurityException;
import java.security.KeyStore;
import java.security.MessageDigest;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/** The server's credentials, sealed with a key that never leaves the phone's key store. */
final class Secrets {
    private static final String STORE = "AndroidKeyStore";
    private static final String KEY = "inocode-credentials";
    private static final String CIPHER = "AES/GCM/NoPadding";
    private static final int IV = 12;
    private static final int TAG_BITS = 128;

    private Secrets() {}

    static synchronized String get(Context context, String user)
            throws GeneralSecurityException, IOException {
        File file = file(context, user);
        if (!file.exists()) {
            return null;
        }
        byte[] sealed = Files.readAllBytes(file.toPath());
        Cipher cipher = Cipher.getInstance(CIPHER);
        cipher.init(Cipher.DECRYPT_MODE, key(), new GCMParameterSpec(TAG_BITS, sealed, 0, IV));
        cipher.updateAAD(user.getBytes(StandardCharsets.UTF_8));
        byte[] plain = cipher.doFinal(sealed, IV, sealed.length - IV);
        return Base64.encodeToString(plain, Base64.NO_WRAP);
    }

    static synchronized void set(Context context, String user, String secret)
            throws GeneralSecurityException, IOException {
        Cipher cipher = Cipher.getInstance(CIPHER);
        cipher.init(Cipher.ENCRYPT_MODE, key());
        cipher.updateAAD(user.getBytes(StandardCharsets.UTF_8));
        byte[] sealed = cipher.doFinal(Base64.decode(secret, Base64.NO_WRAP));
        File file = file(context, user);
        File fresh = new File(file.getPath() + ".new");
        try (FileOutputStream out = new FileOutputStream(fresh)) {
            out.write(cipher.getIV());
            out.write(sealed);
            out.getFD().sync();
        }
        Files.move(fresh.toPath(), file.toPath(), StandardCopyOption.REPLACE_EXISTING);
    }

    static synchronized void delete(Context context, String user)
            throws GeneralSecurityException, IOException {
        Files.deleteIfExists(file(context, user).toPath());
    }

    private static File file(Context context, String user)
            throws GeneralSecurityException, IOException {
        File folder = new File(context.getFilesDir(), "sealed");
        Files.createDirectories(folder.toPath());
        byte[] hash = MessageDigest.getInstance("SHA-256")
                .digest(user.getBytes(StandardCharsets.UTF_8));
        StringBuilder name = new StringBuilder();
        for (byte part : hash) {
            name.append(String.format("%02x", part));
        }
        return new File(folder, name.toString());
    }

    private static SecretKey key() throws GeneralSecurityException, IOException {
        KeyStore store = KeyStore.getInstance(STORE);
        store.load(null);
        SecretKey kept = (SecretKey) store.getKey(KEY, null);
        if (kept != null) {
            return kept;
        }
        KeyGenerator generator =
                KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, STORE);
        generator.init(new KeyGenParameterSpec.Builder(
                        KEY, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build());
        return generator.generateKey();
    }
}
