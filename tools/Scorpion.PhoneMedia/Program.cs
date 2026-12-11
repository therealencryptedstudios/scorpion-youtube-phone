using System.Collections.Concurrent;
using System.Text.Json;
using System.Diagnostics;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using Microsoft.Web.WebView2.Core;
using Microsoft.Web.WebView2.WinForms;

internal static class Program
{
    [STAThread]
    private static void Main(string[] args)
    {
        bool smokeTest = args is ["--smoke-test"];
        int gamePid = Environment.ProcessId;
        if (!smokeTest && (args.Length != 1 || !int.TryParse(args[0], out gamePid)))
            return;

        Application.SetHighDpiMode(HighDpiMode.DpiUnaware);
        using var player = new PhonePlayer(gamePid, Console.OpenStandardOutput(), smokeTest);
        Application.Run(player);
    }
}

internal sealed class PhonePlayer : Form
{
    private const int WidthPx = 512;
    private const int HeightPx = 1024;
    private const int RowBytes = WidthPx * 4;
    private static readonly Rectangle PhoneViewport = new(10, 20, WidthPx - 20, HeightPx - 40);
    private const string Home = "https://m.youtube.com/";
    private readonly int gamePid;
    private readonly Process game;
    private readonly Stream pipe;
    private readonly bool smokeTest;
    private readonly WebView2 view = new() { Dock = DockStyle.Fill };
    private readonly System.Windows.Forms.Timer timer = new() { Interval = 66 };
    private readonly byte[] rgba = new byte[RowBytes * HeightPx];
    private readonly Bitmap frame = new(WidthPx, HeightPx, PixelFormat.Format32bppArgb);
    private readonly ConcurrentQueue<int> commands = new();
    private volatile bool requested;
    private bool active;
    private bool busy;
    private bool exitRequested;
    private bool typing;
    private readonly HashSet<int> heldTypingKeys = [];
    private readonly System.Windows.Forms.Timer typingTimer = new() { Interval = 20 };

    internal PhonePlayer(int gamePid, Stream pipe, bool smokeTest)
    {
        this.gamePid = gamePid;
        this.pipe = pipe;
        this.smokeTest = smokeTest;
        game = Process.GetProcessById(gamePid);
        AutoScaleMode = AutoScaleMode.None;
        FormBorderStyle = FormBorderStyle.None;
        ShowInTaskbar = false;
        StartPosition = FormStartPosition.Manual;
        Rectangle desktop = SystemInformation.VirtualScreen;
        Location = new Point(desktop.Right + 32, desktop.Top);
        ClientSize = PhoneViewport.Size;
        Controls.Add(view);
        Shown += InitializePlayer;
        timer.Tick += UpdatePlayer;
        typingTimer.Tick += SendTypingKeys;
        typingTimer.Start();
        requested = smokeTest;
        if (!smokeTest)
            _ = Task.Run(ReadCommands);
    }

    private void ReadCommands()
    {
        using Stream input = Console.OpenStandardInput();
        try
        {
            int command;
            while ((command = input.ReadByte()) >= 0)
            {
                if (command is 0 or 1)
                {
                    commands.Clear();
                    requested = command == 1;
                }
                else if (requested && command is >= 2 and <= 8)
                    commands.Enqueue(command);
            }
        }
        catch (IOException) { }
        requested = false;
    }

    protected override bool ShowWithoutActivation => true;

    protected override CreateParams CreateParams
    {
        get
        {
            var options = base.CreateParams;
            options.ExStyle |= 0x080000a0; // No activation, tool window, click through.
            return options;
        }
    }

    private async void InitializePlayer(object? sender, EventArgs args)
    {
        try
        {
            string profile = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
                "Scorpion", "PhoneMedia", "WebView2");
            var environment = await CoreWebView2Environment.CreateAsync(userDataFolder: profile);
            await view.EnsureCoreWebView2Async(environment);
            CoreWebView2 browser = view.CoreWebView2;
            browser.Settings.AreDevToolsEnabled = false;
            browser.Settings.AreDefaultContextMenusEnabled = false;
            browser.Settings.AreHostObjectsAllowed = false;
            browser.Settings.IsWebMessageEnabled = true;
            browser.NewWindowRequested += (_, e) => e.Handled = true;
            browser.DownloadStarting += (_, e) => e.Cancel = true;
            browser.NavigationStarting += (_, e) =>
            {
                e.Cancel = !IsYouTube(e.Uri);
                if (!e.Cancel) typing = false;
            };
            browser.IsMuted = true;
            browser.WebMessageReceived += HandleController;
            string currentAgent = browser.Settings.UserAgent;
            string chrome = currentAgent.Split(' ').FirstOrDefault(part => part.StartsWith("Chrome/", StringComparison.Ordinal))
                ?? "Chrome/130.0.0.0";
            browser.Settings.UserAgent =
                $"Mozilla/5.0 (Linux; Android 14; Mobile) AppleWebKit/537.36 (KHTML, like Gecko) {chrome} Mobile Safari/537.36";
            string controller = await File.ReadAllTextAsync(Path.Combine(AppContext.BaseDirectory, "web", "controller.js"));
            await browser.AddScriptToExecuteOnDocumentCreatedAsync(controller);

            browser.NavigationCompleted += (_, e) =>
            {
                if (!e.IsSuccess)
                {
                    if (e.WebErrorStatus != CoreWebView2WebErrorStatus.OperationCanceled)
                        Console.Error.WriteLine($"YouTube navigation: {e.WebErrorStatus}");
                    return;
                }
                timer.Start();
            };
            browser.Navigate(Home);
        }
        catch (Exception error)
        {
            Console.Error.WriteLine($"Scorpion phone media: {error.Message}");
            Close();
        }
    }

    private async void UpdatePlayer(object? sender, EventArgs args)
    {
        if (game.HasExited)
        {
            Close();
            return;
        }
        if (busy || view.CoreWebView2 is not { } browser)
            return;
        busy = true;
        try
        {
            GetWindowThreadProcessId(GetForegroundWindow(), out uint foreground);
            if (requested != active)
            {
                active = requested;
                browser.PostWebMessageAsJson(active ? """{"kind":"open"}""" : """{"kind":"close"}""");
                if (!active)
                {
                    exitRequested = false;
                    typing = false;
                    pipe.WriteByte(0);
                    pipe.Flush();
                }
            }
            browser.IsMuted = !active || foreground != gamePid;
            if (!active)
                return;

            while (commands.TryDequeue(out int command))
            {
                if (command == 8)
                {
                    string result = await browser.ExecuteScriptAsync(
                        "window.scorpionToggleVideoFullscreen?.() ?? false");
                    Console.Error.WriteLine($"YouTube fullscreen: X dispatched, watch player handled={result}.");
                }
                else
                    browser.PostWebMessageAsJson(JsonSerializer.Serialize(new { kind = "pad", command }));
            }

            if (exitRequested)
            {
                exitRequested = false;
                pipe.WriteByte(2);
                pipe.Flush();
                return;
            }

            using var preview = new MemoryStream();
            await browser.CapturePreviewAsync(CoreWebView2CapturePreviewImageFormat.Png, preview);
            preview.Position = 0;
            using var image = Image.FromStream(preview);
            using (Graphics graphics = Graphics.FromImage(frame))
            {
                graphics.Clear(Color.FromArgb(20, 20, 20));
                graphics.DrawImage(image, PhoneViewport);
            }

            var locked = frame.LockBits(new Rectangle(0, 0, WidthPx, HeightPx), ImageLockMode.ReadOnly, frame.PixelFormat);
            try
            {
                for (int row = 0; row < HeightPx; row++)
                    Marshal.Copy(locked.Scan0 + row * locked.Stride, rgba, row * RowBytes, RowBytes);
            }
            finally { frame.UnlockBits(locked); }

            for (int i = 0; i < rgba.Length; i += 4)
                (rgba[i], rgba[i + 2]) = (rgba[i + 2], rgba[i]);
            pipe.WriteByte(1);
            await pipe.WriteAsync(rgba);
            await pipe.FlushAsync();
            if (smokeTest)
                Close();
        }
        catch (IOException) { Close(); }
        catch (Exception error)
        {
            Console.Error.WriteLine($"Scorpion phone media: {error.Message}");
            Close();
        }
        finally { busy = false; }
    }

    private static bool IsYouTube(string address)
    {
        return Uri.TryCreate(address, UriKind.Absolute, out var url) && url.Scheme == Uri.UriSchemeHttps
            && url.IsDefaultPort && url.Host is "m.youtube.com" or "www.youtube.com" or "consent.youtube.com";
    }

    private void SendTypingKeys(object? sender, EventArgs args)
    {
        GetWindowThreadProcessId(GetForegroundWindow(), out uint foreground);
        if (!typing || !active || foreground != gamePid || view.CoreWebView2 is not { } browser)
        {
            heldTypingKeys.Clear();
            return;
        }
        if (GetAsyncKeyState(0x11) < 0 || GetAsyncKeyState(0x12) < 0)
            return;
        for (int key = 0; key <= 'Z'; key++)
        {
            string? text = key switch
            {
                0x08 => "Backspace",
                0x0D => "Enter",
                0x1B => "Escape",
                0x20 => " ",
                >= '0' and <= '9' => ((char)key).ToString(),
                >= 'A' and <= 'Z' => ((char)(GetAsyncKeyState(0x10) < 0 ? key : key + 32)).ToString(),
                _ => null,
            };
            if (text is null)
                continue;
            if (GetAsyncKeyState(key) >= 0)
                heldTypingKeys.Remove(key);
            else if (heldTypingKeys.Add(key))
                browser.PostWebMessageAsJson(JsonSerializer.Serialize(new { kind = "key", key = text }));
        }
    }

    private async void HandleController(object? sender, CoreWebView2WebMessageReceivedEventArgs args)
    {
        if (!active || !IsYouTube(args.Source) || sender is not CoreWebView2 browser)
            return;
        try
        {
            using var message = JsonDocument.Parse(args.WebMessageAsJson);
            var body = message.RootElement;
            if (body.ValueKind != JsonValueKind.Object)
                return;
            if (body.TryGetProperty("exit", out var exit) && exit.ValueKind == JsonValueKind.True)
            {
                exitRequested = true;
                return;
            }
            if (body.TryGetProperty("back", out var back) && back.ValueKind == JsonValueKind.True)
            {
                if (browser.CanGoBack)
                    browser.GoBack();
                else
                    exitRequested = true;
                return;
            }
            if (body.TryGetProperty("escape", out var escape) && escape.ValueKind == JsonValueKind.True)
            {
                const string method = "Input.dispatchKeyEvent";
                await browser.CallDevToolsProtocolMethodAsync(method,
                    """{"type":"rawKeyDown","key":"Escape","code":"Escape","windowsVirtualKeyCode":27}""");
                await browser.CallDevToolsProtocolMethodAsync(method,
                    """{"type":"keyUp","key":"Escape","code":"Escape","windowsVirtualKeyCode":27}""");
                return;
            }
            if (body.TryGetProperty("typing", out var textMode) && textMode.ValueKind is JsonValueKind.True or JsonValueKind.False)
            {
                typing = textMode.GetBoolean();
                return;
            }
            if (!body.TryGetProperty("click", out var point)
                || point.ValueKind != JsonValueKind.Array || point.GetArrayLength() != 2
                || !point[0].TryGetInt32(out int x) || !point[1].TryGetInt32(out int y)
                || x < 0 || x >= view.ClientSize.Width || y < 0 || y >= view.ClientSize.Height)
                return;

            const string mouse = "Input.dispatchMouseEvent";
            await browser.CallDevToolsProtocolMethodAsync(mouse,
                JsonSerializer.Serialize(new { type = "mousePressed", x, y, button = "left", buttons = 1, clickCount = 1 }));
            await browser.CallDevToolsProtocolMethodAsync(mouse,
                JsonSerializer.Serialize(new { type = "mouseReleased", x, y, button = "left", clickCount = 1 }));
        }
        catch (Exception error) when (error is JsonException or InvalidOperationException or COMException)
        {
            Console.Error.WriteLine($"YouTube controller: {error.Message}");
        }
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
            timer.Dispose();
            typingTimer.Dispose();
            frame.Dispose();
            game.Dispose();
            pipe.Dispose();
        }
        base.Dispose(disposing);
    }

    [DllImport("user32.dll")]
    private static extern short GetAsyncKeyState(int key);

    [DllImport("user32.dll")]
    private static extern IntPtr GetForegroundWindow();

    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint processId);
}

