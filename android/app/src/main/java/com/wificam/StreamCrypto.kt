package com.wificam

import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.Mac
import javax.crypto.SecretKeyFactory
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.PBEKeySpec
import javax.crypto.spec.SecretKeySpec

/**
 * Криптография защищённого соединения (должна совпадать с StreamClient.cs / StreamCrypto.cs на ПК):
 *  - PBKDF2-HMAC-SHA256 (пароль + соль → 32-байтовый мастер-ключ);
 *  - взаимная проверка HMAC-SHA256: "server"||salt||clientNonce||serverNonce и "client"||...;
 *  - ключи направлений: HMAC(master, "client-to-server") и HMAC(master, "server-to-client");
 *  - AES-256-GCM: nonce = 4 нулевых байта + 8-байтовый big-endian номер пакета, AAD = тип сообщения,
 *    на проводе ciphertext||tag[16].
 */
object StreamCrypto {
    const val PBKDF2_ITERATIONS = 150000
    private val rng = SecureRandom()

    fun randomBytes(n: Int): ByteArray {
        val b = ByteArray(n)
        rng.nextBytes(b)
        return b
    }

    fun pbkdf2(password: String, salt: ByteArray, iterations: Int, bits: Int = 256): ByteArray {
        val spec = PBEKeySpec(password.toCharArray(), salt, iterations, bits)
        return try {
            SecretKeyFactory.getInstance("PBKDF2WithHmacSHA256").generateSecret(spec).encoded
        } finally {
            spec.clearPassword()
        }
    }

    fun hmacSha256(key: ByteArray, vararg parts: ByteArray): ByteArray {
        val mac = Mac.getInstance("HmacSHA256")
        mac.init(SecretKeySpec(key, "HmacSHA256"))
        for (p in parts) mac.update(p)
        return mac.doFinal()
    }

    fun utf8(s: String): ByteArray = s.toByteArray(Charsets.UTF_8)
}

/** AES-256-GCM для одного направления с порядковым номером пакета. */
class AesGcmDirection(key: ByteArray) {
    private val cipher = Cipher.getInstance("AES/GCM/NoPadding")
    private val keySpec = SecretKeySpec(key, "AES")
    private var seq = 0L

    @Synchronized
    fun encrypt(type: Int, plaintext: ByteArray): ByteArray {
        val nonce = nonce(seq)
        cipher.init(Cipher.ENCRYPT_MODE, keySpec, GCMParameterSpec(128, nonce))
        cipher.updateAAD(byteArrayOf(type.toByte()))
        val out = cipher.doFinal(plaintext)
        seq++
        return out
    }

    @Synchronized
    fun decrypt(type: Int, data: ByteArray): ByteArray {
        val nonce = nonce(seq)
        cipher.init(Cipher.DECRYPT_MODE, keySpec, GCMParameterSpec(128, nonce))
        cipher.updateAAD(byteArrayOf(type.toByte()))
        val out = cipher.doFinal(data)
        seq++
        return out
    }

    private fun nonce(value: Long): ByteArray {
        val b = ByteArray(12)
        var v = value
        for (i in 11 downTo 4) {
            b[i] = (v and 0xFF).toByte()
            v = v ushr 8
        }
        return b
    }
}
