# Builds ReTrack and puts the finished program in the app folder.
$ErrorActionPreference = 'Stop'
& "$PSScriptRoot\build.ps1"
if ($LASTEXITCODE) { exit $LASTEXITCODE }
New-Item -ItemType Directory -Force "$PSScriptRoot\app" | Out-Null
$exe = "$PSScriptRoot\app\ReTrack.exe"
Copy-Item "$PSScriptRoot\target\release\retrack.exe" $exe

# Put the icon, name and version into the program
Add-Type @'
using System; using System.IO; using System.Text; using System.Runtime.InteropServices;
public static class ExeIcon {
    [DllImport("kernel32", CharSet = CharSet.Unicode, SetLastError = true)] static extern IntPtr BeginUpdateResource(string file, bool delete);
    [DllImport("kernel32", SetLastError = true)] static extern bool UpdateResource(IntPtr h, IntPtr type, IntPtr name, ushort lang, byte[] data, int size);
    [DllImport("kernel32", SetLastError = true)] static extern bool EndUpdateResource(IntPtr h, bool discard);
    static void Pad(MemoryStream m) { while (m.Length % 4 != 0) m.WriteByte(0); }
    // One part of a Windows version resource: sizes, name, value, then the parts inside it
    static byte[] Part(string key, byte[] value, int length, short type, params byte[][] inside) {
        var m = new MemoryStream();
        m.Write(new byte[2], 0, 2);
        m.Write(BitConverter.GetBytes((ushort)length), 0, 2);
        m.Write(BitConverter.GetBytes(type), 0, 2);
        byte[] name = Encoding.Unicode.GetBytes(key + "\0");
        m.Write(name, 0, name.Length);
        Pad(m);
        m.Write(value, 0, value.Length);
        foreach (byte[] part in inside) { Pad(m); m.Write(part, 0, part.Length); }
        byte[] all = m.ToArray();
        BitConverter.GetBytes((ushort)all.Length).CopyTo(all, 0);
        return all;
    }
    static byte[] Text(string key, string value) { return Part(key, Encoding.Unicode.GetBytes(value + "\0"), value.Length + 1, 1); }
    static byte[] VersionInfo(string version) {
        var v = new Version(version);
        uint high = (uint)(v.Major << 16 | v.Minor), low = (uint)(v.Build << 16);
        var numbers = new MemoryStream();
        foreach (uint n in new uint[] { 0xFEEF04BD, 0x10000, high, low, high, low, 0x3F, 0, 0x40004, 1, 0, 0, 0 }) numbers.Write(BitConverter.GetBytes(n), 0, 4);
        byte[] none = new byte[0];
        return Part("VS_VERSION_INFO", numbers.ToArray(), 52, 0,
            Part("StringFileInfo", none, 0, 1, Part("040904B0", none, 0, 1,
                Text("FileDescription", "ReTrack"), Text("FileVersion", version), Text("LegalCopyright", "Copyright (c) 2026 yur1o"),
                Text("OriginalFilename", "ReTrack.exe"), Text("ProductName", "ReTrack"), Text("ProductVersion", version))),
            Part("VarFileInfo", none, 0, 1, Part("Translation", new byte[] { 9, 4, 0xB0, 4 }, 4, 0)));
    }
    public static void Set(string exe, string ico, string version) {
        byte[] f = File.ReadAllBytes(ico);
        int n = BitConverter.ToUInt16(f, 4);
        var group = new MemoryStream();
        group.Write(f, 0, 6);
        IntPtr h = BeginUpdateResource(exe, false);
        if (h == IntPtr.Zero) throw new System.ComponentModel.Win32Exception();
        for (int i = 0; i < n; i++) {
            int at = 6 + i * 16, size = BitConverter.ToInt32(f, at + 8), start = BitConverter.ToInt32(f, at + 12);
            byte[] image = new byte[size];
            Array.Copy(f, start, image, 0, size);
            if (!UpdateResource(h, (IntPtr)3, (IntPtr)(i + 1), 0, image, size)) throw new System.ComponentModel.Win32Exception();
            group.Write(f, at, 12);
            group.Write(BitConverter.GetBytes((ushort)(i + 1)), 0, 2);
        }
        if (!UpdateResource(h, (IntPtr)14, (IntPtr)1, 0, group.ToArray(), (int)group.Length)) throw new System.ComponentModel.Win32Exception();
        byte[] info = VersionInfo(version);
        if (!UpdateResource(h, (IntPtr)16, (IntPtr)1, 0x409, info, info.Length)) throw new System.ComponentModel.Win32Exception();
        if (!EndUpdateResource(h, false)) throw new System.ComponentModel.Win32Exception();
    }
}
'@
$version = (Select-String -Path "$PSScriptRoot\Cargo.toml" -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
[ExeIcon]::Set($exe, "$PSScriptRoot\assets\icon.ico", $version)

# Stop if anything about this PC ended up in the program
$text = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes("$PSScriptRoot\app\ReTrack.exe"))
foreach ($private in "\Users\$env:USERNAME", $PSScriptRoot, 'discord.com/api/webhooks/1') {
    if ($text.IndexOf($private, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
        Remove-Item "$PSScriptRoot\app\ReTrack.exe"
        throw "The program contains '$private', so it was not kept."
    }
}

"Ready: $exe"
