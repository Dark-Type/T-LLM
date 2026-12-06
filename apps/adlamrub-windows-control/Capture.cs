using System.Diagnostics;
using System.Runtime.InteropServices;
using Windows.Graphics.Capture;
using Windows.Graphics.DirectX;
using Windows.Graphics.DirectX.Direct3D11;
using Windows.Graphics.Imaging;
using Windows.Storage.Streams;
using Buffer = Windows.Storage.Streams.Buffer;

namespace Adlamrub.WindowsControl;

internal static class Marker
{
    internal static readonly uint[] Palette = [0xff0000, 0x00ff00, 0x0000ff, 0xffff00];

    internal static uint[] Stripe(uint challenge) =>
        [0xff00ff, .. Enumerable.Range(0, 16).Select(i => Palette[(challenge >> (30 - 2 * i)) & 3]), 0x00ffff];

    internal static bool Matches(byte[] data, int width, int height, uint[] stripe)
    {
        bool Near(int x, int y, uint color)
        {
            int p = (y * width + x) * 4;
            return Math.Abs(data[p] - (int)(color & 255)) <= 35
                && Math.Abs(data[p + 1] - (int)((color >> 8) & 255)) <= 35
                && Math.Abs(data[p + 2] - (int)(color >> 16)) <= 35;
        }

        for (int y = 1; y < height; y += 4)
        for (int x = 0; x < width - 72; x += 2)
        {
            if (!Near(x, y, stripe[0]) || x > 1 && Near(x - 2, y, stripe[0])) continue;
            int start = x > 0 && Near(x - 1, y, stripe[0]) ? x - 1 : x;
            int end = x + 1;
            while (end < width && end - start <= 64 && Near(end, y, stripe[0])) end++;
            int size = end - start;
            if (size is < 4 or > 64) continue;
            for (int finish = Math.Max(end, start + 17 * size - 20);
                 finish < Math.Min(width, start + 17 * size + 21); finish++)
            {
                if (!Near(finish, y, stripe[^1])) continue;
                double step = (finish - start) / 17.0;
                if (step >= 4 && Enumerable.Range(0, 17).All(i => Near(start + (int)((i + .5) * step), y, stripe[i])))
                    return true;
            }
        }
        return false;
    }
}

internal sealed class WindowCapture : IDisposable
{
    private readonly GraphicsCaptureItem item;
    private readonly IDirect3DDevice device;
    private readonly Direct3D11CaptureFramePool frames;
    private readonly GraphicsCaptureSession session;
    private readonly uint[] marker;
    private readonly int width;
    private readonly int height;
    private long verifiedAt;
    private int reading;
    private int closed;
    private int disposed;

    public WindowCapture(GraphicsCaptureItem item, uint challenge)
    {
        this.item = item;
        marker = Marker.Stripe(challenge);
        var size = item.Size;
        width = size.Width;
        height = size.Height;
        if (width is < 72 or > 1920 || height is < 12 or > 1080)
            throw new ArgumentException("Select the practice window.");
        device = CreateDevice();
        frames = Direct3D11CaptureFramePool.CreateFreeThreaded(device, DirectXPixelFormat.B8G8R8A8UIntNormalized, 2, size);
        session = frames.CreateCaptureSession(item);
        session.IsCursorCaptureEnabled = false;
        frames.FrameArrived += NewFrame;
        item.Closed += Closed;
        try { session.StartCapture(); }
        catch { Dispose(); throw; }
    }

    public bool Verified => Volatile.Read(ref closed) == 0 && Volatile.Read(ref verifiedAt) is long stamp
        && stamp != 0 && Stopwatch.GetElapsedTime(stamp) < TimeSpan.FromSeconds(2);

    private void Closed(GraphicsCaptureItem sender, object args) => Interlocked.Exchange(ref closed, 1);

    private async void NewFrame(Direct3D11CaptureFramePool sender, object args)
    {
        if (Interlocked.Exchange(ref reading, 1) != 0) return;
        var arriving = Stopwatch.GetTimestamp();
        try
        {
            using var frame = sender.TryGetNextFrame();
            if (frame is null || Volatile.Read(ref closed) != 0) return;
            var size = frame.ContentSize;
            if (size.Width != width || size.Height != height)
            {
                Interlocked.Exchange(ref closed, 1);
                return;
            }
            using var bitmap = await SoftwareBitmap.CreateCopyFromSurfaceAsync(frame.Surface);
            var buffer = new Buffer((uint)(width * height * 4));
            bitmap.CopyToBuffer(buffer);
            var bytes = new byte[width * height * 4];
            using var reader = DataReader.FromBuffer(buffer);
            reader.ReadBytes(bytes);
            Interlocked.Exchange(ref verifiedAt, Marker.Matches(bytes, width, height, marker) ? arriving : 0);
        }
        catch (Exception ex) when (ex is COMException or ArgumentException or ObjectDisposedException)
        {
            Interlocked.Exchange(ref verifiedAt, 0);
        }
        finally { Interlocked.Exchange(ref reading, 0); }
    }

    public void Dispose()
    {
        if (Interlocked.Exchange(ref disposed, 1) != 0) return;
        Interlocked.Exchange(ref closed, 1);
        item.Closed -= Closed;
        frames.FrameArrived -= NewFrame;
        session.Dispose();
        frames.Dispose();
        device.Dispose();
    }

    private static IDirect3DDevice CreateDevice()
    {
        const uint bgraSupport = 0x20;
        Marshal.ThrowExceptionForHR(D3D11CreateDevice(0, 1, 0, bgraSupport, 0, 0, 7, out var d3d, 0, 0));
        try
        {
            var iid = new Guid("54EC77FA-1377-44E6-8C32-88FD5F44C84C"); // IDXGIDevice
            Marshal.ThrowExceptionForHR(Marshal.QueryInterface(d3d, ref iid, out var dxgi));
            try
            {
                Marshal.ThrowExceptionForHR(CreateDirect3D11DeviceFromDXGIDevice(dxgi, out var winrt));
                try { return WinRT.MarshalInterface<IDirect3DDevice>.FromAbi(winrt); }
                finally { Marshal.Release(winrt); }
            }
            finally { Marshal.Release(dxgi); }
        }
        finally { Marshal.Release(d3d); }
    }

    [DllImport("d3d11.dll", ExactSpelling = true)]
    private static extern int D3D11CreateDevice(nint adapter, uint driverType, nint software, uint flags,
        nint levels, uint levelCount, uint sdkVersion, out nint device, nint level, nint immediateContext);

    [DllImport("d3d11.dll", ExactSpelling = true)]
    private static extern int CreateDirect3D11DeviceFromDXGIDevice(nint dxgiDevice, out nint graphicsDevice);
}
