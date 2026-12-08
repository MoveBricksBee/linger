# Shared Shell metadata helpers. Loading this file does not change any window.
function Initialize-ChatgptWindowIdentity {
    if ('Linger.ChatgptWindowIdentity' -as [type]) { return }
    Add-Type -TypeDefinition @'
using System;
using System.Text;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.ComTypes;
namespace Linger {
    public static class ChatgptWindowIdentity {
        [ComImport, Guid("2e941141-7f97-4756-ba1d-9decde894a3d"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        interface ActivationManager {
            [PreserveSig] int ActivateApplication([MarshalAs(UnmanagedType.LPWStr)] string appId,
                [MarshalAs(UnmanagedType.LPWStr)] string arguments, uint options, out uint pid);
        }
        public static uint Activate(string appId, string arguments) {
            object instance = Activator.CreateInstance(Type.GetTypeFromCLSID(new Guid("45BA127D-10A8-46EA-8AB7-56EA9078943C")));
            try {
                uint pid; Marshal.ThrowExceptionForHR(((ActivationManager)instance).ActivateApplication(appId,arguments,2,out pid));
                return pid;
            } finally { Marshal.ReleaseComObject(instance); }
        }
        public delegate bool WindowCallback(IntPtr window, IntPtr parameter);
        [DllImport("user32.dll")] static extern bool EnumWindows(WindowCallback callback, IntPtr parameter);
        [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);
        [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr window, StringBuilder text, int capacity);
        [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr window);
        [StructLayout(LayoutKind.Sequential)] public struct Key { public Guid format; public uint id; }
        [StructLayout(LayoutKind.Explicit, Size=24)] public struct Variant { [FieldOffset(0)] public ushort type; [FieldOffset(8)] public IntPtr text; }
        [ComImport, Guid("886d8eeb-8cf2-4446-8d02-cdba1dbdcf99"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        public interface Store {
            [PreserveSig] int GetCount(out uint count);
            [PreserveSig] int GetAt(uint index, out Key key);
            [PreserveSig] int GetValue(ref Key key, out Variant value);
            [PreserveSig] int SetValue(ref Key key, ref Variant value);
            [PreserveSig] int Commit();
        }
        [DllImport("shell32.dll")] static extern int SHGetPropertyStoreForWindow(IntPtr window, ref Guid iid, [MarshalAs(UnmanagedType.Interface)] out Store store);
        [DllImport("ole32.dll")] static extern int PropVariantClear(ref Variant value);
        static Key AppKey() { return new Key { format = new Guid("9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3"), id = 5 }; }
        static Store WindowStore(IntPtr window) {
            Guid iid = typeof(Store).GUID; Store store;
            Marshal.ThrowExceptionForHR(SHGetPropertyStoreForWindow(window, ref iid, out store));
            return store;
        }
        static void Write(Store store, string appId) {
            Key key = AppKey(); Variant value = new Variant();
            if (appId != null) { value.type = 31; value.text = Marshal.StringToCoTaskMemUni(appId); }
            try { Marshal.ThrowExceptionForHR(store.SetValue(ref key, ref value)); }
            finally { PropVariantClear(ref value); }
        }
        public static string ReadWindow(IntPtr window) {
            Store store = WindowStore(window);
            try {
                Key key = AppKey(); Variant value;
                Marshal.ThrowExceptionForHR(store.GetValue(ref key, out value));
                try { return value.type == 31 ? Marshal.PtrToStringUni(value.text) : null; }
                finally { PropVariantClear(ref value); }
            } finally { Marshal.ReleaseComObject(store); }
        }
        public static void SetWindow(IntPtr window, uint expectedPid, string appId) {
            uint owner; GetWindowThreadProcessId(window, out owner);
            if (owner == 0 || owner != expectedPid) throw new InvalidOperationException("Window no longer belongs to the expected process");
            Store store = WindowStore(window);
            try { Write(store, appId); } finally { Marshal.ReleaseComObject(store); }
            // SetValue itself tells the taskbar to regroup; no window or
            // Explorer restart, activation, input injection or app patching.
        }
        public sealed class WindowInfo {
            public long handle; public string title; public bool visible; public string appId;
        }
        public static WindowInfo[] Windows(uint target) {
            var rows = new List<WindowInfo>();
            EnumWindows((window, parameter) => {
                uint pid; GetWindowThreadProcessId(window, out pid);
                if (pid != target) return true;
                var title = new StringBuilder(512); GetWindowText(window, title, title.Capacity);
                if (title.ToString() == "ChatGPT" || title.ToString() == "Codex") rows.Add(new WindowInfo {
                    handle=window.ToInt64(), title=title.ToString(), visible=IsWindowVisible(window), appId=ReadWindow(window) });
                return true;
            }, IntPtr.Zero);
            return rows.ToArray();
        }
        public static void SetShortcut(string path, string appId) {
            object link = Activator.CreateInstance(Type.GetTypeFromCLSID(new Guid("00021401-0000-0000-C000-000000000046")));
            try {
                var file = (IPersistFile)link; file.Load(path,2);
                var store = (Store)link; Write(store,appId);
                Marshal.ThrowExceptionForHR(store.Commit()); file.Save(path,true);
            } finally { Marshal.ReleaseComObject(link); }
        }
    }
}
'@
}

function Set-ChatgptShortcutIdentity([string]$ShortcutPath, [string]$AppUserModelId) {
    if (-not $AppUserModelId -or $AppUserModelId.Length -gt 128 -or $AppUserModelId -match '\s') { throw 'Invalid desktop application identity.' }
    Initialize-ChatgptWindowIdentity
    [Linger.ChatgptWindowIdentity]::SetShortcut($ShortcutPath, $AppUserModelId)
}

function Start-ChatgptRegisteredApplication([string]$AppUserModelId, [string]$Arguments) {
    if (-not $AppUserModelId -or $AppUserModelId -notmatch '^OpenAI\.Codex_[^\s!]+!App$') { throw 'Unexpected registered desktop identity.' }
    Initialize-ChatgptWindowIdentity
    $identityStartedPid = [Linger.ChatgptWindowIdentity]::Activate($AppUserModelId, $Arguments)
    [pscustomobject]@{Id=$identityStartedPid;launchMethod='registered-package-activation';appUserModelId=$AppUserModelId}
}

function Sync-ChatgptWindowIdentity {
    param([int]$ClientProcessId = 0, [switch]$CheckOnly)
    $identityPackage = Get-AppxPackage -Name 'OpenAI.Codex' | Select-Object -First 1
    if (-not $identityPackage.PackageFamilyName) { throw 'Registered desktop identity was not found.' }
    $identityAppId = $identityPackage.PackageFamilyName + '!App'
    $identityExecutable = Join-Path $identityPackage.InstallLocation 'app\ChatGPT.exe'
    $identityMains = @(Get-CimInstance Win32_Process -Filter "Name = 'ChatGPT.exe'" |
        Where-Object { $_.CommandLine -and $_.CommandLine -notmatch ' --type=' -and
            $_.ExecutablePath -ieq $identityExecutable -and (-not $ClientProcessId -or $_.ProcessId -eq $ClientProcessId) })
    if ($identityMains.Count -ne 1) { throw 'Expected one current registered desktop process; no window was changed.' }
    $identityMain = $identityMains[0]
    Initialize-ChatgptWindowIdentity
    $identityBefore = @([Linger.ChatgptWindowIdentity]::Windows($identityMain.ProcessId))
    if (-not $CheckOnly) {
        foreach ($identityWindow in $identityBefore) {
            if ($identityWindow.appId -ne $identityAppId) {
                [Linger.ChatgptWindowIdentity]::SetWindow([IntPtr]$identityWindow.handle, $identityMain.ProcessId, $identityAppId)
            }
        }
    }
    $identityAfter = @([Linger.ChatgptWindowIdentity]::Windows($identityMain.ProcessId))
    [pscustomobject]@{pid=$identityMain.ProcessId;appUserModelId=$identityAppId;checkOnly=[bool]$CheckOnly;
        before=$identityBefore;after=$identityAfter;windowsVerified=($identityAfter.Count -gt 0 -and
            @($identityAfter | Where-Object {$_.appId -ne $identityAppId}).Count -eq 0)}
}
