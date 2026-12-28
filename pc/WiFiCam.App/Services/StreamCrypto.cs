using System.Buffers.Binary;
using System.Security.Cryptography;

namespace WiFiCam.Services;

/// <summary>
/// Шифрование сообщений протокола (AES-256-GCM) для одного направления.
/// Nonce = 4 нулевых байта + 8-байтовый big-endian порядковый номер сообщения (с 0);
/// AAD = байт типа сообщения. Ключ свой для каждого направления, поэтому счётчики независимы.
/// Формат зашифрованного payload на проводе: ciphertext || tag[16] (длина = plaintext + 16).
/// Должно совпадать с AesGcmDirection в android/app/src/main/java/com/wificam/StreamCrypto.kt.
/// </summary>
internal sealed class AesGcmFrameCipher : IDisposable
{
    public const int TagSize = 16;
    public const int NonceSize = 12;

    private readonly AesGcm _aes;
    private readonly object _sync = new();
    private ulong _seq;

    public AesGcmFrameCipher(byte[] key)
    {
        _aes = new AesGcm(key, TagSize);
    }

    public byte[] Encrypt(byte type, byte[] plaintext)
    {
        lock (_sync)
        {
            byte[] output = new byte[plaintext.Length + TagSize];
            Span<byte> nonce = stackalloc byte[NonceSize];
            WriteNonce(nonce, _seq);
            Span<byte> cipher = output.AsSpan(0, plaintext.Length);
            Span<byte> tag = output.AsSpan(plaintext.Length, TagSize);
            Span<byte> aad = stackalloc byte[1];
            aad[0] = type;
            _aes.Encrypt(nonce, plaintext, cipher, tag, aad);
            _seq++;
            return output;
        }
    }

    public byte[] Decrypt(byte type, byte[] data)
    {
        lock (_sync)
        {
            if (data.Length < TagSize)
                throw new CryptographicException("Слишком короткий зашифрованный пакет");
            int plainLen = data.Length - TagSize;
            byte[] plaintext = new byte[plainLen];
            Span<byte> nonce = stackalloc byte[NonceSize];
            WriteNonce(nonce, _seq);
            Span<byte> aad = stackalloc byte[1];
            aad[0] = type;
            _aes.Decrypt(nonce, data.AsSpan(0, plainLen), data.AsSpan(plainLen, TagSize), plaintext, aad);
            _seq++;
            return plaintext;
        }
    }

    private static void WriteNonce(Span<byte> nonce, ulong seq)
    {
        nonce.Slice(0, 4).Clear();
        BinaryPrimitives.WriteUInt64BigEndian(nonce.Slice(4, 8), seq);
    }

    public void Dispose() => _aes.Dispose();
}
