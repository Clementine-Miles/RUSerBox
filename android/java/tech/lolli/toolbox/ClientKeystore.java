package tech.lolli.toolbox;

import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyPermanentlyInvalidatedException;
import android.security.keystore.KeyProperties;
import android.security.keystore.UserNotAuthenticatedException;

import java.io.IOException;
import java.security.GeneralSecurityException;
import java.security.Key;
import java.security.KeyStore;
import java.security.ProviderException;
import java.util.Arrays;

import javax.crypto.AEADBadTagException;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/** Android Keystore operations for the native client. All methods run on the caller's worker. */
final class ClientKeystore {
    private static final String PROVIDER = "AndroidKeyStore";
    private static final String ALIAS = "tech.lolli.toolbox.native-client.wrap.v1";
    private static final String TRANSFORMATION = "AES/GCM/NoPadding";
    private static final int VERSION = 1;
    private static final int IV_BYTES = 12;
    private static final int KEY_BYTES = 32;
    private static final int TAG_BITS = 128;
    private static final int WRAPPED_BYTES = 1 + IV_BYTES + KEY_BYTES + TAG_BITS / 8;

    // JNI responses carry a status byte followed by the payload on success.
    private static final byte MISSING = 1;
    private static final byte UNAVAILABLE = 2;
    private static final byte AUTHENTICATION_REQUIRED = 3;
    private static final byte INVALIDATED = 4;
    private static final byte AUTHENTICATION = 5;

    private ClientKeystore() {}

    private static KeyStore keyStore() throws GeneralSecurityException, IOException {
        KeyStore store = KeyStore.getInstance(PROVIDER);
        store.load(null);
        return store;
    }

    private static synchronized SecretKey wrappingKey(boolean provision)
            throws GeneralSecurityException, IOException {
        KeyStore store = keyStore();
        Key key = store.getKey(ALIAS, null);
        if (key == null && provision) {
            if (store.containsAlias(ALIAS)) {
                throw new GeneralSecurityException("Keystore entry is not accessible");
            }
            KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, PROVIDER);
            generator.init(new KeyGenParameterSpec.Builder(ALIAS,
                    KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setKeySize(256)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setRandomizedEncryptionRequired(true)
                    .build());
            return generator.generateKey();
        }
        if (key != null && !(key instanceof SecretKey)) {
            throw new GeneralSecurityException("Unexpected Keystore entry type");
        }
        return (SecretKey) key;
    }

    static byte[] wrap(byte[] aad, byte[] master) {
        try {
            if (master.length != KEY_BYTES) {
                return new byte[]{AUTHENTICATION};
            }
            Cipher cipher = Cipher.getInstance(TRANSFORMATION);
            cipher.init(Cipher.ENCRYPT_MODE, wrappingKey(true));
            cipher.updateAAD(aad);
            byte[] iv = cipher.getIV();
            byte[] sealed = cipher.doFinal(master);
            if (iv.length != IV_BYTES || sealed.length != KEY_BYTES + TAG_BITS / 8) {
                return new byte[]{UNAVAILABLE};
            }
            byte[] result = new byte[1 + WRAPPED_BYTES];
            result[1] = VERSION;
            System.arraycopy(iv, 0, result, 2, IV_BYTES);
            System.arraycopy(sealed, 0, result, 2 + IV_BYTES, sealed.length);
            return result;
        } catch (GeneralSecurityException | IOException | ProviderException error) {
            return failure(error);
        } finally {
            Arrays.fill(master, (byte) 0);
        }
    }

    static byte[] unwrap(byte[] aad, byte[] wrapped) {
        if (wrapped.length != WRAPPED_BYTES || wrapped[0] != VERSION) {
            return new byte[]{AUTHENTICATION};
        }
        try {
            SecretKey key = wrappingKey(false);
            if (key == null) {
                return new byte[]{MISSING};
            }
            Cipher cipher = Cipher.getInstance(TRANSFORMATION);
            cipher.init(Cipher.DECRYPT_MODE, key, new GCMParameterSpec(TAG_BITS, wrapped, 1, IV_BYTES));
            cipher.updateAAD(aad);
            byte[] master = cipher.doFinal(wrapped, 1 + IV_BYTES, WRAPPED_BYTES - 1 - IV_BYTES);
            try {
                if (master.length != KEY_BYTES) {
                    return new byte[]{AUTHENTICATION};
                }
                byte[] result = new byte[1 + KEY_BYTES];
                System.arraycopy(master, 0, result, 1, KEY_BYTES);
                return result;
            } finally {
                Arrays.fill(master, (byte) 0);
            }
        } catch (GeneralSecurityException | IOException | ProviderException error) {
            return failure(error);
        }
    }

    private static byte[] failure(Exception error) {
        if (error instanceof KeyPermanentlyInvalidatedException) {
            return new byte[]{INVALIDATED};
        }
        if (error instanceof UserNotAuthenticatedException) {
            return new byte[]{AUTHENTICATION_REQUIRED};
        }
        if (error instanceof AEADBadTagException) {
            return new byte[]{AUTHENTICATION};
        }
        return new byte[]{UNAVAILABLE};
    }
}
