using System.Collections.Concurrent;
using System.Net;
using System.Net.NetworkInformation;
using System.Net.Sockets;
using System.Text;
using System.Text.Json;
using WiFiCam.Models;

namespace WiFiCam.Services;

/// <summary>
/// Поиск телефонов в локальной сети: периодически шлём UDP-broadcast WIFICAM_DISCOVER_V1
/// на порт 45890 и собираем ответы-офферы.
/// </summary>
public sealed class DiscoveryService : IDisposable
{
    public const int DiscoveryPort = 45890;
    public const string DiscoveryRequest = "WIFICAM_DISCOVER_V1";

    private readonly ConcurrentDictionary<string, PhoneDevice> _devices = new();
    private readonly CancellationTokenSource _cts = new();
    private UdpClient? _udp;
    private Thread? _receiveThread;
    private Thread? _sendThread;

    public void Start()
    {
        _udp = new UdpClient(new IPEndPoint(IPAddress.Any, 0)) { EnableBroadcast = true };
        _receiveThread = new Thread(ReceiveLoop) { IsBackground = true, Name = "DiscoveryRecv" };
        _sendThread = new Thread(SendLoop) { IsBackground = true, Name = "DiscoverySend" };
        _receiveThread.Start();
        _sendThread.Start();
    }

    public List<PhoneDevice> GetSnapshot()
    {
        Prune();
        return _devices.Values
            .OrderBy(d => d.Name, StringComparer.OrdinalIgnoreCase)
            .ToList();
    }

    private void SendLoop()
    {
        while (!_cts.IsCancellationRequested)
        {
            try { SendQuery(); } catch { /* сеть может быть недоступна */ }
            _cts.Token.WaitHandle.WaitOne(700);
        }
    }

    private void SendQuery()
    {
        var udp = _udp;
        if (udp == null) return;

        var data = Encoding.ASCII.GetBytes(DiscoveryRequest);
        var targets = new HashSet<IPAddress> { IPAddress.Broadcast };

        try
        {
            foreach (var ni in NetworkInterface.GetAllNetworkInterfaces())
            {
                if (ni.OperationalStatus != OperationalStatus.Up) continue;
                if (ni.NetworkInterfaceType == NetworkInterfaceType.Loopback) continue;
                if (ni.NetworkInterfaceType == NetworkInterfaceType.Tunnel) continue;
                foreach (var ua in ni.GetIPProperties().UnicastAddresses)
                {
                    if (ua.Address.AddressFamily != AddressFamily.InterNetwork) continue;
                    var mask = ua.IPv4Mask;
                    if (mask == null) continue;
                    var addr = ua.Address.GetAddressBytes();
                    var m = mask.GetAddressBytes();
                    var bcast = new byte[4];
                    for (int i = 0; i < 4; i++) bcast[i] = (byte)(addr[i] | (m[i] ^ 255));
                    targets.Add(new IPAddress(bcast));
                }
            }
        }
        catch
        {
            // оставляем только 255.255.255.255
        }

        foreach (var target in targets)
        {
            try { udp.Send(data, data.Length, new IPEndPoint(target, DiscoveryPort)); }
            catch { /* некоторые интерфейсы могут не поддерживать broadcast */ }
        }
    }

    private void ReceiveLoop()
    {
        while (!_cts.IsCancellationRequested)
        {
            try
            {
                var udp = _udp;
                if (udp == null) break;
                IPEndPoint? remote = new IPEndPoint(IPAddress.Any, 0);
                var data = udp.Receive(ref remote);
                HandlePacket(data, remote);
            }
            catch (SocketException)
            {
                if (_cts.IsCancellationRequested) break;
                Thread.Sleep(50);
            }
            catch (ObjectDisposedException)
            {
                break;
            }
            catch
            {
                // игнорируем мусорные пакеты
            }
        }
    }

    private void HandlePacket(byte[] data, IPEndPoint remote)
    {
        try
        {
            using var doc = JsonDocument.Parse(data);
            var root = doc.RootElement;
            if (root.ValueKind != JsonValueKind.Object) return;
            if (!root.TryGetProperty("type", out var typeEl) || typeEl.GetString() != "offer") return;

            string? id = root.TryGetProperty("id", out var idEl) ? idEl.GetString() : null;
            if (string.IsNullOrWhiteSpace(id)) id = remote.Address.ToString();

            string? name = root.TryGetProperty("name", out var nameEl) ? nameEl.GetString() : null;
            int port = 45891;
            if (root.TryGetProperty("port", out var portEl) && portEl.ValueKind == JsonValueKind.Number &&
                portEl.TryGetInt32(out var p) && p > 0 && p < 65536)
                port = p;

            _devices[id!] = new PhoneDevice
            {
                Id = id!,
                Name = string.IsNullOrWhiteSpace(name) ? "Android" : name!.Trim(),
                Ip = remote.Address.ToString(),
                Port = port,
                LastSeenUtc = DateTime.UtcNow
            };
            Prune();
        }
        catch
        {
            // не наш пакет
        }
    }

    private void Prune()
    {
        var now = DateTime.UtcNow;
        foreach (var kv in _devices)
        {
            if ((now - kv.Value.LastSeenUtc).TotalSeconds > 4.5)
                _devices.TryRemove(kv.Key, out _);
        }
    }

    public void Dispose()
    {
        _cts.Cancel();
        try { _udp?.Close(); } catch { }
        _cts.Dispose();
    }
}
