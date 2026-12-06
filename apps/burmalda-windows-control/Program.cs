using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Shapes;
using System.Windows.Threading;
using Windows.Graphics.Capture;

namespace Adlamrub.WindowsControl;

internal static class Program
{
    internal const string WindowTitle = "Adlamrub Practice Form";
    internal const string Note = "Practice note";
    internal const string Save = "Save practice note";
    internal const string NoteId = "burmalda.practice.note";
    internal const string SaveId = "burmalda.practice.save";

    [STAThread]
    public static void Main(string[] args)
    {
        var app = new Application();
        if (args.Length == 3 && args[0] == "--fixture"
            && uint.TryParse(args[1], out var challenge) && int.TryParse(args[2], out var parent))
        {
            using var owner = Process.GetProcessById(parent);
            app.Run(PracticeWindow(challenge, owner));
            return;
        }
        if (args.Length != 0 || !int.TryParse(Environment.GetEnvironmentVariable("BURMALDA_AGENT_PID"), out int backend))
            return;
        using var agent = Process.GetProcessById(backend);
        using var companion = new Companion(agent);
        app.Run(companion.Window);
    }

    private static Window PracticeWindow(uint challenge, Process owner)
    {
        var stack = new StackPanel { Margin = new Thickness(20) };
        var stripe = new StackPanel { Orientation = Orientation.Horizontal, UseLayoutRounding = true };
        foreach (uint color in Marker.Stripe(challenge))
        {
            stripe.Children.Add(new Rectangle {
                Width = 14, Height = 12,
                Fill = new SolidColorBrush(Color.FromRgb((byte)(color >> 16), (byte)(color >> 8), (byte)color)),
                SnapsToDevicePixels = true
            });
        }
        var pulse = new Rectangle { Width = 10, Height = 4, HorizontalAlignment = HorizontalAlignment.Left };
        stack.Children.Add(stripe);
        stack.Children.Add(pulse);
        stack.Children.Add(new TextBlock { Text = Note, Margin = new Thickness(0, 8, 0, 4) });
        var note = new TextBox { MinHeight = 26 };
        AutomationProperties.SetAutomationId(note, NoteId);
        AutomationProperties.SetName(note, Note);
        stack.Children.Add(note);
        var button = new Button { Content = Save, Margin = new Thickness(0, 8, 0, 8) };
        AutomationProperties.SetAutomationId(button, SaveId);
        stack.Children.Add(button);
        var status = new TextBlock { Text = "No note saved" };
        button.Click += (_, _) => status.Text = note.Text.Length == 0 ? "No note to save" : "Practice note saved";
        stack.Children.Add(status);
        var window = new Window {
            Title = $"{WindowTitle} {challenge:X8}", Width = 400, Height = 250,
            Content = stack, ResizeMode = ResizeMode.NoResize, WindowStartupLocation = WindowStartupLocation.CenterScreen,
        };
        var timer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(300) };
        timer.Tick += (_, _) =>
        {
            if (owner.HasExited) window.Close();
            else pulse.Fill = pulse.Fill == Brushes.Black ? Brushes.White : Brushes.Black;
        };
        window.Closed += (_, _) => timer.Stop();
        timer.Start();
        return window;
    }
}

internal sealed class Companion : IDisposable
{
    internal Window Window { get; }
    private readonly TextBlock status = new() { TextWrapping = TextWrapping.Wrap };
    private readonly Guid device = Guid.NewGuid();
    private readonly Process backend;
    private readonly DispatcherTimer timer = new() { Interval = TimeSpan.FromMilliseconds(400) };
    private Selection? selected;
    private Process? fixture;
    private Session? session;
    private bool picking;

    private sealed record Selection(Guid Id, Process Process, nint Handle, string Title, WindowCapture Capture, long Since)
    {
        public bool Live => !Process.HasExited && Stopwatch.GetElapsedTime(Since) < TimeSpan.FromMinutes(2);
        public bool Ready => Live && Capture.Verified;
    }
    private sealed record Session(Guid Id, Selection Selection, long Started, TimeSpan Lifetime)
    {
        public bool Active => Stopwatch.GetElapsedTime(Started) < Lifetime;
        public Snapshot? Snapshot { get; set; }
    }
    private sealed record Snapshot(Guid Id, int[] Window, Dictionary<Guid, Control> Controls);
    private sealed record Control(int[] Identity, string Label, string? Value, string Kind, object Pattern);

    public Companion(Process backend)
    {
        this.backend = backend;
        var stack = new StackPanel { Margin = new Thickness(20) };
        var choose = new Button { Content = "Choose practice window", Margin = new Thickness(0, 0, 0, 8) };
        var stop = new Button { Content = "Stop sharing", Margin = new Thickness(0, 0, 0, 10) };
        status.Text = "Choose the practice window to enable the Adlamrub demo.";
        choose.Click += async (_, _) => await Pick();
        stop.Click += (_, _) => StopSharing();
        stack.Children.Add(choose);
        stack.Children.Add(stop);
        stack.Children.Add(status);
        Window = new Window { Title = "Adlamrub Windows Control", Width = 450, Height = 210, Content = stack };
        Window.Loaded += (_, _) => _ = Task.Run(Serve);
        timer.Tick += (_, _) =>
        {
            if (backend.HasExited)
            {
                Window.Close();
                return;
            }
            var selection = Volatile.Read(ref selected);
            if (selection is null) return;
            if (!selection.Live) StopSharing();
            else status.Text = selection.Ready ? "Practice window verified. Refresh the target list in Adlamrub."
                : "Waiting for a fresh frame from the selected practice window.";
        };
        timer.Start();
    }

    private async Task Pick()
    {
        if (picking) return;
        StopSharing();
        if (!GraphicsCaptureSession.IsSupported())
        {
            status.Text = "Windows Graphics Capture is unavailable.";
            return;
        }
        picking = true;
        Process? started = null;
        try
        {
            uint challenge = BitConverter.ToUInt32(RandomNumberGenerator.GetBytes(4));
            string title = $"{Program.WindowTitle} {challenge:X8}";
            var start = new ProcessStartInfo(Environment.ProcessPath!) {
                UseShellExecute = false, CreateNoWindow = true,
                RedirectStandardInput = true, RedirectStandardOutput = true
            };
            start.ArgumentList.Add("--fixture");
            start.ArgumentList.Add(challenge.ToString(CultureInfo.InvariantCulture));
            start.ArgumentList.Add(Environment.ProcessId.ToString(CultureInfo.InvariantCulture));
            started = Process.Start(start) ?? throw new InvalidOperationException();
            fixture = started;
            var waiting = Stopwatch.StartNew();
            nint hwnd = 0;
            while (fixture == started && !started.HasExited && waiting.Elapsed < TimeSpan.FromSeconds(8))
            {
                started.Refresh();
                hwnd = started.MainWindowHandle;
                if (hwnd != 0 && started.MainWindowTitle == title) break;
                await Task.Delay(100);
            }
            if (fixture != started) return;
            if (hwnd == 0 || started.MainWindowTitle != title) throw new InvalidOperationException();
            status.Text = $"Select {title} in the Windows picker.";
            var picker = new GraphicsCapturePicker();
            WinRT.Interop.InitializeWithWindow.Initialize(picker, new WindowInteropHelper(Window).Handle);
            var item = await picker.PickSingleItemAsync();
            if (fixture != started) return;
            if (item is null || item.DisplayName != title)
            {
                StopSharing("Select the practice form window in the system picker.");
                return;
            }
            var capture = new WindowCapture(item, challenge);
            Volatile.Write(ref selected, new Selection(Guid.NewGuid(), started, hwnd, title, capture, Stopwatch.GetTimestamp()));
        }
        catch (Exception ex) when (ex is InvalidOperationException or ArgumentException
            or System.ComponentModel.Win32Exception or System.Runtime.InteropServices.COMException)
        {
            if (fixture == started) StopSharing("Window capture was unavailable. Choose the practice window again.");
        }
        finally { picking = false; }
    }

    private void StopSharing(string message = "Sharing is stopped.")
    {
        Interlocked.Exchange(ref selected, null)?.Capture.Dispose();
        if (fixture is not null)
        {
            if (!fixture.HasExited) fixture.Kill();
            fixture = null;
        }
        status.Text = message;
    }

    public void Dispose()
    {
        timer.Stop();
        StopSharing();
    }

    private void Serve()
    {
        using var input = Console.OpenStandardInput();
        using var reader = new BufferedStream(input);
        using var output = new StreamWriter(Console.OpenStandardOutput(), new UTF8Encoding(false)) { AutoFlush = true };
        while (ReadRequest(reader) is byte[] bytes)
        {
            object response;
            try
            {
                using var request = JsonDocument.Parse(bytes);
                response = new { value = Handle(request.RootElement) };
            }
            catch (Rejected ex) { response = new { error = new { code = ex.Code, message = ex.Message } }; }
            catch (Exception ex) when (ex is InvalidOperationException or ArgumentException or KeyNotFoundException
                or FormatException or JsonException or ElementNotAvailableException or System.Runtime.InteropServices.COMException)
            {
                response = new { error = new { code = "control_device_unavailable", message = "Windows could not confirm the accessibility operation." } };
            }
            try { output.WriteLine(JsonSerializer.Serialize(response)); }
            catch (IOException) { break; }
        }
        Window.Dispatcher.InvokeAsync(Window.Close);
    }

    private static byte[]? ReadRequest(Stream input)
    {
        using var bytes = new MemoryStream();
        while (bytes.Length < 8192)
        {
            int next = input.ReadByte();
            if (next < 0) return null;
            if (next == '\n') return bytes.ToArray();
            bytes.WriteByte((byte)next);
        }
        return null;
    }

    private object? Handle(JsonElement request)
    {
        var operation = request.GetProperty("op").GetString();
        var selection = Volatile.Read(ref selected);
        if (operation == "targets")
        {
            if (selection is null || !selection.Ready) return Array.Empty<object>();
            FindWindow(selection);
            return new[] { new { device_id = device, target_id = selection.Id, device_label = "This Windows PC",
                window_label = selection.Title, simulated = false } };
        }
        if (operation == "stop")
        {
            if (session?.Id == request.GetProperty("control_id").GetGuid()) session = null;
            return null;
        }
        if (selection is null || !selection.Ready) throw Stale();
        if (operation == "open")
        {
            FindWindow(selection);
            var binding = request.GetProperty("session");
            var target = binding.GetProperty("target");
            var lifetime = binding.GetProperty("expires_at").GetDateTimeOffset() - DateTimeOffset.UtcNow;
            if (target.GetProperty("device_id").GetGuid() != device || target.GetProperty("target_id").GetGuid() != selection.Id
                || target.GetProperty("simulated").GetBoolean() || binding.GetProperty("status").GetString() != "active"
                || lifetime <= TimeSpan.Zero || (session?.Active == true && session.Selection == selection))
                throw Closed();
            session = new Session(binding.GetProperty("id").GetGuid(), selection, Stopwatch.GetTimestamp(),
                lifetime < TimeSpan.FromMinutes(2) ? lifetime : TimeSpan.FromMinutes(2));
            return null;
        }
        if (session is null || !session.Active || session.Selection != selection
            || session.Id != request.GetProperty("control_id").GetGuid()) throw Closed();
        var previous = session.Snapshot;
        session.Snapshot = null;
        if (operation == "observe")
        {
            var root = FindWindow(selection);
            var controls = Controls(root, selection.Process.Id);
            var snapshot = new Snapshot(Guid.NewGuid(), root.GetRuntimeId(), controls.ToDictionary(_ => Guid.NewGuid()));
            session.Snapshot = snapshot;
            return new {
                snapshot_id = snapshot.Id, selection = new { device_id = device, target_id = selection.Id },
                elements = snapshot.Controls.Select(pair => new {
                    id = pair.Key, label = pair.Value.Label, value = pair.Value.Value,
                    role = pair.Value.Kind == "click" ? "button" : "text_field", supported_inputs = new[] { pair.Value.Kind }
                }).ToArray()
            };
        }
        if (operation != "execute") throw Stale();
        Execute(request, selection, session, previous);
        return null;
    }

    private static AutomationElement FindWindow(Selection selection)
    {
        var root = AutomationElement.FromHandle(selection.Handle);
        var current = root.Current;
        if (current.ProcessId != selection.Process.Id || current.Name != selection.Title
            || current.ControlType != ControlType.Window || current.IsOffscreen) throw Stale();
        return root;
    }

    private static IEnumerable<Control> Controls(AutomationElement root, int pid)
    {
        foreach (var id in new[] { Program.NoteId, Program.SaveId })
        {
            var found = root.FindAll(TreeScope.Descendants, new PropertyCondition(AutomationElement.AutomationIdProperty, id));
            if (found.Count != 1) continue;
            var element = found[0];
            var current = element.Current;
            if (current.ProcessId != pid || !current.IsEnabled || current.IsOffscreen || current.IsPassword) continue;
            if (id == Program.NoteId && current.ControlType == ControlType.Edit
                && current.Name == Program.Note && element.TryGetCurrentPattern(ValuePattern.Pattern, out var value)
                && value is ValuePattern field && !field.Current.IsReadOnly)
            {
                var text = field.Current.Value;
                if (Encoding.UTF8.GetByteCount(text) <= 512)
                    yield return new Control(element.GetRuntimeId(), Program.Note, text, "type_text", field);
            }
            if (id == Program.SaveId && current.ControlType == ControlType.Button
                && current.Name == Program.Save && element.TryGetCurrentPattern(InvokePattern.Pattern, out var invoke))
                yield return new Control(element.GetRuntimeId(), Program.Save, null, "click", invoke);
        }
    }

    private void Execute(JsonElement request, Selection selection, Session active, Snapshot? previous)
    {
        var proposal = request.GetProperty("proposal");
        var input = proposal.GetProperty("input");
        if (previous is null || previous.Id != proposal.GetProperty("snapshot_id").GetGuid()
            || !previous.Controls.TryGetValue(proposal.GetProperty("element_id").GetGuid(), out var prior))
            throw Stale();
        if (prior.Kind != input.GetProperty("kind").GetString()) throw Stale();
        var text = input.TryGetProperty("text", out var payload) ? payload.GetString() : null;
        if (prior.Kind == "type_text"
            && (text is null || Encoding.UTF8.GetByteCount(text) is < 1 or > 512 || text.Any(char.IsControl)))
            throw new Rejected("invalid_tool_arguments", "Supply one short line of practice text.");
        if (prior.Kind == "click" && text is not null) throw Stale();
        var root = FindWindow(selection);
        if (!previous.Window.SequenceEqual(root.GetRuntimeId())) throw Stale();
        var current = Controls(root, selection.Process.Id).SingleOrDefault(item => item.Label == prior.Label
            && item.Kind == prior.Kind && item.Value == prior.Value && item.Identity.SequenceEqual(prior.Identity));
        if (current is null) throw Stale();
        long now = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        long expires = request.GetProperty("expires_at_ms").GetInt64();
        if (expires <= now || expires > now + 30_000 || backend.HasExited || !active.Active || !selection.Ready
            || Volatile.Read(ref selected) != selection) throw Closed();
        if (current.Pattern is ValuePattern field) field.SetValue(text!);
        else if (current.Pattern is InvokePattern button) button.Invoke();
        else throw Stale();
    }

    private static Rejected Stale() => new("control_target_stale", "The practice window or observed control changed.");
    private static Rejected Closed() => new("control_closed", "The practice window session has stopped or expired.");

    private sealed class Rejected(string code, string message) : Exception(message)
    {
        public string Code { get; } = code;
    }
}
