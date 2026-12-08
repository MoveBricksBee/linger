"""Owned Windows AppContainer + Job controller for team certification probes.

Not imported by Linger. The experimental OS API is mandatory; no unrestricted
fallback, host ACL changes outside the owned tree, loopback exemption, or machine
policy changes. A unique SID gets access only to explicitly owned directories.
"""
import ctypes as c
from ctypes import wintypes as w
import os
from pathlib import Path
import struct
import subprocess
import time
import uuid


class StartupInfo(c.Structure):
    _fields_ = [("cb", w.DWORD), ("lpReserved", w.LPWSTR), ("lpDesktop", w.LPWSTR),
                ("lpTitle", w.LPWSTR), ("dwX", w.DWORD), ("dwY", w.DWORD),
                ("dwXSize", w.DWORD), ("dwYSize", w.DWORD), ("dwXCountChars", w.DWORD),
                ("dwYCountChars", w.DWORD), ("dwFillAttribute", w.DWORD),
                ("dwFlags", w.DWORD), ("wShowWindow", w.WORD), ("cbReserved2", w.WORD),
                ("lpReserved2", c.c_void_p), ("hStdInput", w.HANDLE),
                ("hStdOutput", w.HANDLE), ("hStdError", w.HANDLE)]


class ProcessInfo(c.Structure):
    _fields_ = [("process", w.HANDLE), ("thread", w.HANDLE),
                ("pid", w.DWORD), ("tid", w.DWORD)]


class BasicLimits(c.Structure):
    _fields_ = [("process_time", c.c_int64), ("job_time", c.c_int64),
                ("flags", w.DWORD), ("minimum_working_set", c.c_size_t),
                ("maximum_working_set", c.c_size_t), ("active_process_limit", w.DWORD),
                ("affinity", c.c_size_t), ("priority_class", w.DWORD),
                ("scheduling_class", w.DWORD)]


class IoCounters(c.Structure):
    _fields_ = [(name, c.c_uint64) for name in
                ("read_operations", "write_operations", "other_operations",
                 "read_bytes", "write_bytes", "other_bytes")]


class ExtendedLimits(c.Structure):
    _fields_ = [("basic", BasicLimits), ("io", IoCounters),
                ("process_memory", c.c_size_t), ("job_memory", c.c_size_t),
                ("peak_process_memory", c.c_size_t), ("peak_job_memory", c.c_size_t)]


class Accounting(c.Structure):
    _fields_ = [(name, c.c_int64) for name in
                ("user_time", "kernel_time", "period_user_time", "period_kernel_time")] + [
                (name, w.DWORD) for name in ("page_faults", "total_processes", "active_processes", "terminated")]


def specification(read_write, read_only, internet=False):
    """Encode the selected fields of Microsoft's SBOX 0.1.0 FlatBuffer schema.

    Field slots are pinned by BaseContainerSpecification.fbs. This is an inert
    encoder; the OS validates the complete buffer before creating any process.
    UI restrictions are enforced by our own Job before resuming the process.
    """
    data = bytearray(80)
    struct.pack_into("<I4s", data, 0, 40, b"SBOX")
    slots = [4, 8, 0, 0, 0, 10, 24, 28, 32, 0, 0]
    struct.pack_into("<13H", data, 8, 26, 40, *slots)
    struct.pack_into("<i", data, 40, 32)
    data[48] = 1  # app_container
    data[50] = 1  # least_privilege (LPAC)

    def align():
        while len(data) % 4:
            data.append(0)

    def string(text):
        align()
        offset = len(data)
        encoded = text.encode("utf-8")
        data.extend(struct.pack("<I", len(encoded)) + encoded + b"\0")
        return offset

    def pointer(field, value):
        struct.pack_into("<I", data, field, value - field)

    pointer(44, string("0.1.0"))
    pointer(64, string("registryRead,internetClient" if internet else "registryRead"))
    for field, paths in [(68, read_write), (72, read_only)]:
        align()
        vector = len(data)
        data.extend(struct.pack("<I", len(paths)) + bytes(4 * len(paths)))
        pointer(field, vector)
        for index, path in enumerate(paths):
            pointer(vector + 4 + index * 4, string(str(Path(path).resolve(strict=True))))
    align()
    return bytes(data)


def clean_environment(root):
    allowed = {"systemroot", "windir", "comspec", "pathext", "path", "programfiles",
               "programfiles(x86)", "programdata", "userprofile", "lang", "lc_all"}
    env = {key: value for key, value in os.environ.items() if key.lower() in allowed}
    for key, directory in [("TEMP", "temp"), ("TMP", "temp"), ("APPDATA", "roaming"),
                           ("LOCALAPPDATA", "local"), ("CODEX_HOME", "native-home"),
                           ("CODEX_ELECTRON_USER_DATA_PATH", "user-data")]:
        value = Path(root) / directory
        value.mkdir(parents=True, exist_ok=True)
        env[key] = str(value)
    return env


class OwnedSandbox:
    def __init__(self, memory_mib=2048):
        if os.name != "nt":
            raise RuntimeError("windows_required")
        self.identity = "LingerTeamProbe_" + uuid.uuid4().hex
        self.kernel = c.WinDLL("kernel32", use_last_error=True)
        self.engine = c.WinDLL(str(Path(os.environ["SystemRoot"]) / "System32/processmodel.dll"),
                              winmode=0x800, use_last_error=True)
        self.create = self.engine.Experimental_CreateProcessInSandbox
        self.create.restype = w.BOOL
        self.create.argtypes = [w.LPCWSTR, w.LPWSTR, c.c_void_p, c.c_void_p, w.BOOL,
                                w.DWORD, c.c_void_p, w.LPCWSTR, c.POINTER(StartupInfo),
                                w.LPCWSTR, c.c_void_p, w.DWORD, c.POINTER(ProcessInfo)]
        signatures = {
            "CreateJobObjectW": ([c.c_void_p, w.LPCWSTR], w.HANDLE),
            "SetInformationJobObject": ([w.HANDLE, c.c_int, c.c_void_p, w.DWORD], w.BOOL),
            "AssignProcessToJobObject": ([w.HANDLE, w.HANDLE], w.BOOL),
            "TerminateJobObject": ([w.HANDLE, w.UINT], w.BOOL),
            "TerminateProcess": ([w.HANDLE, w.UINT], w.BOOL),
            "QueryInformationJobObject": ([w.HANDLE, c.c_int, c.c_void_p, w.DWORD, c.c_void_p], w.BOOL),
            "ResumeThread": ([w.HANDLE], w.DWORD),
            "WaitForSingleObject": ([w.HANDLE, w.DWORD], w.DWORD),
            "GetExitCodeProcess": ([w.HANDLE, c.POINTER(w.DWORD)], w.BOOL),
            "CloseHandle": ([w.HANDLE], w.BOOL),
        }
        for name, (args, result) in signatures.items():
            function = getattr(self.kernel, name)
            function.argtypes, function.restype = args, result
        self.job = self.kernel.CreateJobObjectW(None, None)
        if not self.job:
            raise c.WinError(c.get_last_error())
        self.info = ProcessInfo()
        self.created = False
        self.profile_attempted = False
        self.acl_paths = []
        self.low_paths = []
        try:
            limits = ExtendedLimits()
            limits.basic.flags = 0x2000 | 0x8 | 0x200  # kill-on-close, process count, job memory
            limits.basic.active_process_limit = 128
            limits.job_memory = memory_mib * 1024 * 1024
            self.check(self.kernel.SetInformationJobObject(self.job, 9, c.byref(limits), c.sizeof(limits)))
            ui = w.DWORD(0xFF)  # deny access to external USER handles/clipboard/system settings
            self.check(self.kernel.SetInformationJobObject(self.job, 4, c.byref(ui), c.sizeof(ui)))
        except BaseException:
            self.close()
            raise

    @staticmethod
    def check(value):
        if not value:
            raise c.WinError(c.get_last_error())

    def grant_owned_paths(self, root, read_write, read_only):
        root = Path(root).resolve(strict=True)
        userenv = c.WinDLL("userenv", use_last_error=True)
        userenv.DeriveAppContainerSidFromAppContainerName.argtypes = [w.LPCWSTR, c.POINTER(c.c_void_p)]
        userenv.DeriveAppContainerSidFromAppContainerName.restype = c.c_long
        sid = c.c_void_p()
        status = userenv.DeriveAppContainerSidFromAppContainerName(self.identity, c.byref(sid))
        if status != 0:
            raise RuntimeError("derive_owned_appcontainer_sid_failed:" + str(status))
        advapi = c.WinDLL("advapi32", use_last_error=True)
        advapi.ConvertSidToStringSidW.argtypes = [c.c_void_p, c.POINTER(w.LPWSTR)]
        text = w.LPWSTR()
        self.kernel.LocalFree.argtypes = [c.c_void_p]
        self.kernel.LocalFree.restype = c.c_void_p
        try:
            self.check(advapi.ConvertSidToStringSidW(sid, c.byref(text)))
            self.sid = text.value
        finally:
            self.kernel.LocalFree(sid)
            if text:
                self.kernel.LocalFree(c.cast(text, c.c_void_p))
        targets = [(root, "RX")] + [(Path(p), "(OI)(CI)(RX)") for p in read_only] + [(Path(p), "(OI)(CI)(M)") for p in read_write]
        for directory, rights in targets:
            canonical = directory.resolve(strict=True)
            if not canonical.is_relative_to(root) or not canonical.is_dir():
                raise RuntimeError("acl_target_outside_owned_root")
            subprocess.run([str(Path(os.environ["SystemRoot"]) / "System32/icacls.exe"), str(canonical),
                            "/grant", "*" + self.sid + ":" + rights], check=True, capture_output=True,
                           creationflags=0x08000000, timeout=15)
            self.acl_paths.append((canonical, root))
            if rights.endswith("(M)"):
                subprocess.run([str(Path(os.environ["SystemRoot"]) / "System32/icacls.exe"), str(canonical),
                                "/setintegritylevel", "(OI)(CI)L"], check=True, capture_output=True,
                               creationflags=0x08000000, timeout=15)
                self.low_paths.append((canonical, root))

    def start(self, executable, arguments, cwd, environment, read_write, read_only, internet=False):
        if self.created:
            raise RuntimeError("sandbox_already_used")
        spec = specification(read_write, read_only, internet)
        spec_buffer = c.create_string_buffer(spec)
        env = c.create_unicode_buffer("\0".join(key + "=" + value for key, value in
                                               sorted(environment.items(), key=lambda pair: pair[0].upper())) + "\0\0")
        command = c.create_unicode_buffer(subprocess.list2cmdline([str(executable), *map(str, arguments)]))
        startup = StartupInfo()
        startup.cb = c.sizeof(startup)
        startup.dwFlags = 1
        startup.wShowWindow = 0  # SW_HIDE, no visible interactive window requested
        self.profile_attempted = True
        self.check(self.create(str(executable), command, None, None, False,
                               0x4 | 0x400 | 0x08000000, env, str(cwd), c.byref(startup), self.identity,
                               spec_buffer, len(spec), c.byref(self.info)))
        self.created = True
        try:
            # Suspended process cannot spawn children before ownership is established.
            self.check(self.kernel.AssignProcessToJobObject(self.job, self.info.process))
            if self.kernel.ResumeThread(self.info.thread) == 0xFFFFFFFF:
                raise c.WinError(c.get_last_error())
        except BaseException:
            self.kernel.TerminateProcess(self.info.process, 1)
            self.kernel.WaitForSingleObject(self.info.process, 5000)
            raise

    def active_processes(self):
        value = Accounting()
        self.check(self.kernel.QueryInformationJobObject(self.job, 1, c.byref(value), c.sizeof(value), None))
        return value.active_processes

    def job_configuration(self):
        ui, limits = w.DWORD(), ExtendedLimits()
        self.check(self.kernel.QueryInformationJobObject(self.job, 4, c.byref(ui), c.sizeof(ui), None))
        self.check(self.kernel.QueryInformationJobObject(self.job, 9, c.byref(limits), c.sizeof(limits), None))
        return {"uiRestrictions": ui.value, "memoryBytes": limits.job_memory,
                "processLimit": limits.basic.active_process_limit,
                "killOnClose": bool(limits.basic.flags & 0x2000)}

    def wait(self, milliseconds):
        return self.kernel.WaitForSingleObject(self.info.process, milliseconds) == 0

    def exit_code(self):
        result = w.DWORD()
        self.check(self.kernel.GetExitCodeProcess(self.info.process, c.byref(result)))
        return result.value

    def close(self):
        result = {"ownedProcessesStopped": True, "profileCleanupHresult": None,
                  "ownedAclGrantsRemoved": True, "ownedIntegrityLabelsReset": True}
        if getattr(self, "job", None):
            self.kernel.TerminateJobObject(self.job, 0)
            deadline = time.monotonic() + 10
            while self.active_processes() and time.monotonic() < deadline:
                time.sleep(0.05)
            result["ownedProcessesStopped"] = self.active_processes() == 0
            self.kernel.CloseHandle(self.job)
            self.job = None
        for name in ("thread", "process"):
            handle = getattr(getattr(self, "info", None), name, None)
            if handle:
                self.kernel.CloseHandle(handle)
                setattr(self.info, name, None)
        # These are freshly created probe directories, originally Medium IL.
        for directory, root in reversed(getattr(self, "low_paths", [])):
            try:
                if not directory.exists():
                    continue
                if directory.resolve(strict=True) != directory or not directory.is_relative_to(root):
                    raise RuntimeError("integrity_cleanup_target_changed")
                subprocess.run([str(Path(os.environ["SystemRoot"]) / "System32/icacls.exe"), str(directory),
                                "/setintegritylevel", "(OI)(CI)M"], check=True, capture_output=True,
                               creationflags=0x08000000, timeout=15)
            except Exception:
                result["ownedIntegrityLabelsReset"] = False
        self.low_paths = []
        for directory, root in reversed(getattr(self, "acl_paths", [])):
            try:
                if not directory.exists():
                    continue
                if directory.resolve(strict=True) != directory or not directory.is_relative_to(root):
                    raise RuntimeError("acl_cleanup_target_changed")
                subprocess.run([str(Path(os.environ["SystemRoot"]) / "System32/icacls.exe"), str(directory),
                                "/remove:g", "*" + self.sid], check=True, capture_output=True,
                               creationflags=0x08000000, timeout=15)
            except Exception:
                result["ownedAclGrantsRemoved"] = False
        self.acl_paths = []
        if getattr(self, "profile_attempted", False):
            userenv = c.WinDLL("userenv", use_last_error=True)
            userenv.DeleteAppContainerProfile.argtypes = [w.LPCWSTR]
            userenv.DeleteAppContainerProfile.restype = c.c_long
            result["profileCleanupHresult"] = userenv.DeleteAppContainerProfile(self.identity)
            self.created = False
            self.profile_attempted = False
        return result
