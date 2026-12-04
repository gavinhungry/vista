// Disposable Windows 11 visual fixture. From a PowerShell prompt at the repo root:
// & "$env:windir\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /r:Accessibility.dll /r:System.Windows.Forms.dll /r:System.Drawing.dll "/out:$env:TEMP\RendererProbe.exe" src\overlay\visual_test\RendererProbe.cs
// & "$env:TEMP\RendererProbe.exe"
// To drive Vista's real overview in both preview modes:
// $test = cargo test --no-run --message-format=json | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object { $_.profile.test -and $_.executable }
// & "$env:TEMP\RendererProbe.exe" --overview $test.executable
// Use --hosted-close instead to exercise the close-recovery prototype.
// Run on the interactive desktop with at least one desktop icon unobscured.
// Exit 0 means the shell, stack and first-frame checks passed; the exterior
// shadow is a separate measurement. Only numeric results leave the process.
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Runtime.InteropServices;
using System.Text;
using System.Windows.Forms;
using Accessibility;

class RendererProbe {
  [StructLayout(LayoutKind.Sequential)]
  struct Rect {
    public int left, top, right, bottom;
    public Rect(Rectangle r) { left = r.Left; top = r.Top; right = r.Right; bottom = r.Bottom; }
    public Rectangle Bounds { get { return Rectangle.FromLTRB(left, top, right, bottom); } }
  }

  [StructLayout(LayoutKind.Sequential)]
  struct Properties {
    public uint flags;
    public Rect destination, source;
    public byte opacity;
    public int visible, clientOnly;
  }

  delegate bool Visit(IntPtr hwnd, IntPtr data);
  [DllImport("user32")] static extern bool EnumWindows(Visit visit, IntPtr data);
  [DllImport("user32")] static extern bool EnumChildWindows(IntPtr parent, Visit visit, IntPtr data);
  [DllImport("user32", CharSet = CharSet.Unicode)]
  static extern int GetClassName(IntPtr hwnd, StringBuilder text, int size);
  [DllImport("user32")] static extern IntPtr GetShellWindow();
  [DllImport("user32")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
  [DllImport("user32")] static extern bool IsWindowVisible(IntPtr hwnd);
  [DllImport("user32")] static extern bool GetWindowRect(IntPtr hwnd, out Rect rect);
  [DllImport("user32")] static extern bool SetProcessDpiAwarenessContext(IntPtr context);
  [DllImport("user32")] static extern IntPtr WindowFromPoint(Point p);
  [DllImport("user32")] static extern bool IsChild(IntPtr parent, IntPtr hwnd);
  [DllImport("oleacc")] static extern int AccessibleObjectFromWindow(IntPtr hwnd, uint objectId,
    ref Guid iid, [MarshalAs(UnmanagedType.Interface)] out IAccessible obj);
  [DllImport("dwmapi")] static extern int DwmRegisterThumbnail(IntPtr dest, IntPtr src, out IntPtr thumb);
  [DllImport("dwmapi")] static extern int DwmQueryThumbnailSourceSize(IntPtr thumb, out Size size);
  [DllImport("dwmapi")] static extern int DwmUpdateThumbnailProperties(IntPtr thumb, ref Properties props);
  [DllImport("dwmapi")] static extern int DwmUnregisterThumbnail(IntPtr thumb);
  [DllImport("dwmapi")] static extern int DwmFlush();
  [DllImport("dwmapi")] static extern int DwmGetWindowAttribute(IntPtr hwnd, int attribute,
    out Rect value, int size);

  static string Class(IntPtr h) {
    var name = new StringBuilder(256);
    GetClassName(h, name, name.Capacity);
    return name.ToString();
  }

  static IntPtr Descendant(IntPtr root, string name) {
    IntPtr found = IntPtr.Zero;
    EnumChildWindows(root, delegate(IntPtr h, IntPtr unused) {
      if (Class(h) != name) return true;
      found = h;
      return false;
    }, IntPtr.Zero);
    return found;
  }

  static IntPtr ShellHost(out IntPtr list) {
    var shell = GetShellWindow();
    uint explorer;
    GetWindowThreadProcessId(shell, out explorer);
    var hosts = new List<IntPtr> { shell };
    EnumWindows(delegate(IntPtr h, IntPtr unused) {
      if (h != shell) hosts.Add(h);
      return true;
    }, IntPtr.Zero);
    foreach (var host in hosts) {
      uint pid;
      GetWindowThreadProcessId(host, out pid);
      if (pid != explorer || !IsWindowVisible(host)) continue;
      // Explorer folder windows also contain a DefView.
      if (host != shell && Class(host) != "Progman" && Class(host) != "WorkerW") continue;
      var view = Descendant(host, "SHELLDLL_DefView");
      if (view == IntPtr.Zero) continue;
      list = Descendant(view, "SysListView32");
      if (list != IntPtr.Zero) return host;
    }
    list = IntPtr.Zero;
    return IntPtr.Zero;
  }

  // Get actual desktop item coordinates without reading Explorer's memory.
  static Rectangle VisibleIcon(IntPtr list, Rectangle work) {
    if (!IsWindowVisible(list)) return Rectangle.Empty;
    Guid iid = typeof(IAccessible).GUID;
    IAccessible items;
    Marshal.ThrowExceptionForHR(AccessibleObjectFromWindow(list, 0xfffffffc, ref iid, out items));
    int count = items.accChildCount;
    for (int id = 1; id <= count; id++) {
      int x, y, w, h;
      items.accLocation(out x, out y, out w, out h, id);
      var r = new Rectangle(x, y, w, h);
      if (w < 8 || h < 8 || w > 200 || h > 200 || !work.Contains(r)) continue;
      bool visible = true;
      for (int py = y; py < r.Bottom && visible; py += 4)
        for (int px = x; px < r.Right && visible; px += 4) {
          var hit = WindowFromPoint(new Point(px, py));
          visible = hit == list || IsChild(list, hit);
        }
      if (visible) return r;
    }
    return Rectangle.Empty;
  }

  static void Present() {
    Application.DoEvents();
    Marshal.ThrowExceptionForHR(DwmFlush());
    Marshal.ThrowExceptionForHR(DwmFlush());
  }

  static Bitmap Sample(Rectangle r) {
    var image = new Bitmap(r.Width, r.Height);
    using (var g = Graphics.FromImage(image))
      g.CopyFromScreen(r.Location, Point.Empty, r.Size);
    return image;
  }

  static Form Window(Rectangle bounds, Color color, FormBorderStyle style) {
    return new Form {
      StartPosition = FormStartPosition.Manual, FormBorderStyle = style,
      Bounds = bounds, BackColor = color, ShowInTaskbar = false, TopMost = true
    };
  }

  sealed class Thumbnail : IDisposable {
    IntPtr handle;
    public readonly Size Size;
    public Thumbnail(Form dest, IntPtr source) {
      Marshal.ThrowExceptionForHR(DwmRegisterThumbnail(dest.Handle, source, out handle));
      try {
        Marshal.ThrowExceptionForHR(DwmQueryThumbnailSourceSize(handle, out Size));
      } catch { Dispose(); throw; }
    }
    public void Place(Rectangle dest, byte opacity, Rectangle? source = null) {
      var p = new Properties { flags = 1 | 4 | 8, destination = new Rect(dest),
        opacity = opacity, visible = 1 };
      if (source.HasValue) { p.flags |= 2; p.source = new Rect(source.Value); }
      Marshal.ThrowExceptionForHR(DwmUpdateThumbnailProperties(handle, ref p));
    }
    public void Dispose() {
      if (handle != IntPtr.Zero) DwmUnregisterThumbnail(handle);
      handle = IntPtr.Zero;
    }
  }

  static int Difference(Color a, Color b) {
    return Math.Max(Math.Abs(a.R - b.R), Math.Max(Math.Abs(a.G - b.G), Math.Abs(a.B - b.B)));
  }

  static Color Pixel(Form dest, int x, int y) {
    using (var pixel = Sample(new Rectangle(dest.PointToScreen(new Point(x, y)), new Size(1, 1))))
      return pixel.GetPixel(0, 0);
  }

  static bool CheckPixel(Form dest, int x, int y, Color expected, string test) {
    var actual = Pixel(dest, x, y);
    Console.WriteLine("{0}: {1:X8} expected {2:X8}", test, actual.ToArgb(), expected.ToArgb());
    return Difference(actual, expected) <= 8;
  }

  static bool CheckShell(Form dest, IntPtr host, Rectangle icon, Bitmap reference) {
    Rect bounds;
    if (!GetWindowRect(host, out bounds)) throw new InvalidOperationException("No shell bounds");
    using (var thumb = new Thumbnail(dest, host)) {
      var r = bounds.Bounds;
      Console.WriteLine("Shell {0}, bounds {1}, source {2}", Class(host), r, thumb.Size);
      if (reference == null) return false;
      var crop = Rectangle.FromLTRB(
        (icon.Left - r.Left) * thumb.Size.Width / r.Width,
        (icon.Top - r.Top) * thumb.Size.Height / r.Height,
        (icon.Right - r.Left) * thumb.Size.Width / r.Width,
        (icon.Bottom - r.Top) * thumb.Size.Height / r.Height);
      thumb.Place(new Rectangle(Point.Empty, icon.Size), 255, crop);
      Present();
      using (var sampled = Sample(new Rectangle(dest.PointToScreen(Point.Empty), icon.Size))) {
        int different = 0;
        for (int y = 0; y < icon.Height; y++)
          for (int x = 0; x < icon.Width; x++)
            if (Difference(reference.GetPixel(x, y), sampled.GetPixel(x, y)) > 8) different++;
        Console.WriteLine("Occluded icon + label: {0}/{1} pixels differ by >8", different, icon.Width * icon.Height);
        // Does this shell source also cover visuals below it? Probe the same
        // crop over black and white instead of inferring alpha from its RGB.
        dest.BackColor = Color.Black;
        dest.Refresh();
        Present();
        using (var black = Sample(new Rectangle(dest.PointToScreen(Point.Empty), icon.Size))) {
          int changed = 0;
          for (int y = 0; y < icon.Height; y++)
            for (int x = 0; x < icon.Width; x++)
              if (Difference(black.GetPixel(x, y), sampled.GetPixel(x, y)) > 8) changed++;
          Console.WriteLine("Shell pixels affected by changing the base: {0}/{1}", changed, icon.Width * icon.Height);
        }
        dest.BackColor = Color.White;
        dest.Refresh();
        return different <= icon.Width * icon.Height / 100;
      }
    }
  }

  // Put a destination over a fixture-only background, with one registered
  // thumbnail and a distinct base. A plain-base frame fails the inner sample;
  // a destination that hasn't appeared yet fails the outer sample.
  static bool CheckFirstFrame(Form dest, Form b) {
    using (var next = Window(dest.Bounds, Color.Black, FormBorderStyle.None))
    using (var tb = new Thumbnail(next, b.Handle)) {
      tb.Place(new Rectangle(40, 40, 200, 180), 255);
      next.Show();
      Application.DoEvents();
      Marshal.ThrowExceptionForHR(DwmFlush());
      bool ok = CheckPixel(next, 100, 140, b.BackColor, "first presented thumbnail");
      ok &= CheckPixel(next, 20, 20, Color.Black, "first presented base");
      next.Hide();
      Application.DoEvents();
      Marshal.ThrowExceptionForHR(DwmFlush());
      return ok & CheckPixel(dest, 100, 140, Color.White, "first refresh after hide");
    }
  }

  // Compare the real exterior with the corresponding thumbnail pixel at
  // native scale over the same white background. Include invisible resize
  // margins in the destination if DWM reports them as part of the source.
  static void CheckShadow(Form dest, Form b) {
    var old = b.Bounds;
    b.Location = dest.PointToScreen(new Point(70, 45));
    b.Activate();
    Present();
    Rect wr, frame;
    if (!GetWindowRect(b.Handle, out wr)) throw new InvalidOperationException("No B bounds");
    Marshal.ThrowExceptionForHR(DwmGetWindowAttribute(b.Handle, 9, out frame, Marshal.SizeOf(typeof(Rect))));
    var sample = dest.PointToClient(new Point((frame.left + frame.right) / 2, frame.bottom + 3));
    var real = Pixel(dest, sample.X, sample.Y);
    b.Bounds = old;
    Present();
    var background = Pixel(dest, sample.X, sample.Y);
    using (var thumb = new Thumbnail(dest, b.Handle)) {
      var bounds = thumb.Size == wr.Bounds.Size ? wr.Bounds : frame.Bounds;
      if (thumb.Size != bounds.Size) {
        Console.WriteLine("Shadow comparison unavailable: unmapped source size {0}", thumb.Size);
        return;
      }
      thumb.Place(new Rectangle(dest.PointToClient(bounds.Location), bounds.Size), 255);
      Present();
      Console.WriteLine("3px below B frame: base {0:X8}, real {1:X8}, thumbnail {2:X8}",
        background.ToArgb(), real.ToArgb(), Pixel(dest, sample.X, sample.Y).ToArgb());
    }
  }

  static int Run() {
    if (!Environment.UserInteractive || Process.GetCurrentProcess().SessionId == 0)
      throw new InvalidOperationException("Run on the interactive Explorer desktop.");
    if (!SetProcessDpiAwarenessContext(new IntPtr(-4)))
      throw new InvalidOperationException("Physical pixel coordinates unavailable.");
    var work = Screen.PrimaryScreen.WorkingArea;
    if (work.Width < 800 || work.Height < 500) throw new InvalidOperationException("Work area too small");
    IntPtr list;
    var host = ShellHost(out list);
    var icon = host == IntPtr.Zero ? Rectangle.Empty : VisibleIcon(list, work);
    if (icon.IsEmpty) Console.WriteLine("No unobscured reference icon; shell isolation unverified.");
    var cover = icon.IsEmpty ? new Rectangle(work.Left + 20, work.Top + 20, 180, 160) : icon;
    cover.Inflate(50, 60);
    cover.X = Math.Max(work.Left, Math.Min(cover.X, work.Right - cover.Width));
    cover.Y = Math.Max(work.Top, Math.Min(cover.Y, work.Bottom - cover.Height));
    var destBox = new Rectangle(cover.Left < work.Left + work.Width / 2 ? work.Right - 380 : work.Left + 10,
      work.Top + 20, 360, 300);
    using (var reference = icon.IsEmpty ? null : Sample(icon))
    using (var a = Window(cover, Color.Red, FormBorderStyle.None))
    using (var tool = Window(new Rectangle(cover.Right - 40, cover.Top + 50, 100, 80), Color.Lime, FormBorderStyle.FixedToolWindow))
    using (var b = Window(new Rectangle(cover.Right, cover.Top, 160, 140), Color.Blue, FormBorderStyle.Sizable))
    using (var dest = Window(destBox, Color.White, FormBorderStyle.None)) {
      // A layered owned tool window with both opaque and color-keyed pixels.
      tool.TransparencyKey = Color.Magenta;
      tool.Controls.Add(new Panel { BackColor = Color.Magenta, Bounds = new Rectangle(8, 8, 15, 20) });
      a.Show();
      tool.Show(a);
      b.Show();
      dest.Show();
      // Let Windows finish its own show animations before taking references.
      var settle = Stopwatch.StartNew();
      while (settle.ElapsedMilliseconds < 350) Present();
      Present();
      bool ok = true;
      if (!icon.IsEmpty) {
        using (var covered = Sample(icon)) {
          for (int y = 0; y < icon.Height; y++)
            for (int x = 0; x < icon.Width; x++)
              ok &= Difference(covered.GetPixel(x, y), Color.Red) <= 8;
        }
        Console.WriteLine("Fixture covers reference icon: {0}", ok);
      }
      ok &= host != IntPtr.Zero && CheckShell(dest, host, icon, reference);
      // Keep a shell registration below the three application sources.
      using (var shell = host == IntPtr.Zero ? null : new Thumbnail(dest, host))
      using (var ta = new Thumbnail(dest, a.Handle))
      using (var tp = new Thumbnail(dest, tool.Handle))
      using (var tb = new Thumbnail(dest, b.Handle)) {
        if (shell != null) shell.Place(new Rectangle(0, 0, 320, 190), 255);
        Rect toolBounds;
        if (!GetWindowRect(tool.Handle, out toolBounds))
          throw new InvalidOperationException("No tool bounds");
        var hole = tool.PointToScreen(new Point(15, 18));
        int holeX = 60 + (hole.X - toolBounds.left) * 160 / toolBounds.Bounds.Width;
        int holeY = 40 + (hole.Y - toolBounds.top) * 140 / toolBounds.Bounds.Height;
        for (int step = 0; step < 3; step++) {
          b.BackColor = step == 1 ? Color.Yellow : Color.Blue;
          b.Refresh();
          ta.Place(new Rectangle(10 + 5 * step, 20, 160, 140), 255);
          tb.Place(new Rectangle(140 + 5 * step, 50, 160, 140), 255);
          byte opacity = (byte)(255 - 100 * step);
          tp.Place(new Rectangle(60, 40, 160, 140), opacity);
          Present();
          ok &= CheckPixel(dest, 45, 110, Color.Red, "A");
          ok &= CheckPixel(dest, 115, 130, Color.FromArgb(255 - opacity, opacity, 0), "tool over A");
          ok &= CheckPixel(dest, holeX, holeY, Color.Red, "A through layered tool");
          ok &= CheckPixel(dest, 190, 145, b.BackColor, "live B over tool");
        }
      }
      CheckShadow(dest, b);
      dest.Activate();
      Present();
      ok &= CheckFirstFrame(dest, b);
      return ok ? 0 : 2;
    }
  }

  // Pass --overview <vista test executable> to sample the production paths.
  static int Overview(string exe) {
    if (!Environment.UserInteractive || !SetProcessDpiAwarenessContext(new IntPtr(-4)))
      throw new InvalidOperationException("Interactive physical-pixel desktop required");
    var work = Screen.PrimaryScreen.WorkingArea;
    var area = new Rectangle(work.Left + 12, work.Top + 16, 300, 210);
    using (var a = Window(area, Color.Red, FormBorderStyle.Sizable))
    using (var tool = Window(new Rectangle(work.Left + 3, work.Top + 2, 100, 75), Color.Lime, FormBorderStyle.FixedToolWindow))
    using (var card = Window(area, Color.Blue, FormBorderStyle.Sizable)) {
      a.ShowInTaskbar = card.ShowInTaskbar = true;
      a.Text = "Vista probe A";
      // Thin glyphs and high-contrast edges reveal a one-pixel crop or
      // resampling error that the uniform middle of the window conceals.
      a.Paint += delegate(object sender, PaintEventArgs e) {
        e.Graphics.DrawString("Terminal |il1| 0123456789", a.Font, Brushes.White, 16, 32);
        for (int i = 0; i < 24; i++)
          e.Graphics.FillRectangle(Brushes.Black, 18 + i * 5, 60, 2, 15);
      };
      card.Text = "Vista probe card";
      card.Show();
      card.WindowState = FormWindowState.Minimized;
      a.Show();
      tool.Show(a);
      foreach (string mode in new string[] { "thumbnails", "capture" })
      using (var incoming = Window(new Rectangle(work.Left + 420, work.Top + 280, 260, 220), Color.Cyan, FormBorderStyle.Sizable))
      using (var rear = Window(area, Color.Fuchsia, FormBorderStyle.Sizable)) {
        incoming.TopMost = false;
        incoming.ShowInTaskbar = true;
        incoming.Text = "Vista incoming window";
        rear.TopMost = a.TopMost = false;
        rear.ShowInTaskbar = true;
        rear.Text = "Vista probe rear";
        rear.Show();
        a.Activate();
        tool.BringToFront();
        var settle = Stopwatch.StartNew();
        while (settle.ElapsedMilliseconds < 350) Present();
        var start = new ProcessStartInfo(exe, "--ignored --exact overlay::visual_test::overview --nocapture");
        start.UseShellExecute = false;
        start.EnvironmentVariables["VISTA_PROBE_MODE"] = mode;
        start.EnvironmentVariables["VISTA_PROBE_APP"] = a.Handle.ToInt64().ToString();
        start.EnvironmentVariables["VISTA_PROBE_INCOMING"] = incoming.Handle.ToInt64().ToString();
        start.EnvironmentVariables["VISTA_PROBE_CARD"] = card.Handle.ToInt64().ToString();
        start.EnvironmentVariables["VISTA_PROBE_REAR"] = rear.Handle.ToInt64().ToString();
        var sample = tool.PointToScreen(new Point(24, 24));
        start.EnvironmentVariables["VISTA_PROBE_X"] = sample.X.ToString();
        start.EnvironmentVariables["VISTA_PROBE_Y"] = sample.Y.ToString();
        using (var child = Process.Start(start)) {
          var elapsed = Stopwatch.StartNew();
          while (!child.HasExited) {
            Application.DoEvents();
            if (elapsed.ElapsedMilliseconds > 30000) {
              child.Kill();
              throw new TimeoutException("Overview test stalled");
            }
            child.WaitForExit(3);
          }
          if (child.ExitCode != 0) return child.ExitCode;
        }
      }
    }
    return 0;
  }

  [STAThread]
  static int Main(string[] args) {
    if (args.Length == 2 && args[0] == "--hosted-close") return HostedClose(args[1]);
    try { return args.Length == 2 && args[0] == "--overview" ? Overview(args[1]) : Run(); }
    catch (Exception e) { Console.Error.WriteLine(e); return 1; }
  }

  sealed class CloseFixture : Form {
    readonly string behavior;
    public bool answered;
    public CloseFixture(string behavior) { this.behavior = behavior; Text = "Vista close fixture"; }
    protected override void WndProc(ref Message m) {
      if (m.Msg == 0x10 && behavior == "ignore") return;
      base.WndProc(ref m);
    }
    protected override void OnFormClosing(FormClosingEventArgs e) {
      if (behavior == "delay" || behavior == "slow-prompt") System.Threading.Thread.Sleep(600);
      if (behavior.EndsWith("prompt")) {
        using (var dialog = new Form { Text = "Vista save fixture" })
        using (var button = new Button { Text = "Cancel", DialogResult = DialogResult.Cancel })
        using (var timeout = new Timer { Interval = 6000 }) {
          dialog.Controls.Add(button);
          dialog.AcceptButton = button;
          timeout.Tick += delegate { dialog.Close(); };
          timeout.Start();
          answered = dialog.ShowDialog(this) == DialogResult.Cancel;
        }
      }
      e.Cancel = true;
      base.OnFormClosing(e);
    }
  }

  static int HostedClose(string exe) {
    foreach (var behavior in new[] { "cancel", "ignore", "delay", "prompt", "slow-prompt", "exit" }) {
      using (var form = new CloseFixture(behavior)) {
        form.Show();
        Present();
        var start = new ProcessStartInfo(exe, "--ignored --exact overlay::visual_test::hosted_close_recovery --nocapture");
        start.UseShellExecute = false;
        start.EnvironmentVariables["VISTA_PROBE_OWNER"] = form.Handle.ToInt64().ToString();
        start.EnvironmentVariables["VISTA_PROBE_BEHAVIOR"] = behavior;
        using (var child = Process.Start(start)) {
          var time = Stopwatch.StartNew();
          while (!child.HasExited) {
            Application.DoEvents();
            if (time.ElapsedMilliseconds > 20000) { child.Kill(); throw new TimeoutException(); }
            child.WaitForExit(3);
          }
          if (child.ExitCode != 0) return child.ExitCode;
          if (behavior.EndsWith("prompt") && !form.answered) throw new InvalidOperationException("Prompt did not accept Cancel");
        }
      }
    }
    return 0;
  }
}
