"""OS input for the isolated chrome example, restricted to its explicit PID."""
import ctypes
from ctypes import wintypes
import json
import sys
import time

pid, action = int(sys.argv[1]), sys.argv[2]
user = ctypes.WinDLL('user32', use_last_error=True)
user.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
user.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
user.GetWindowRect.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.RECT)]
user.ClientToScreen.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.POINT)]
user.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user.GetWindowLongW.argtypes = [wintypes.HWND, ctypes.c_int]
user.ShowWindow.argtypes = [wintypes.HWND, ctypes.c_int]
user.SetForegroundWindow.argtypes = [wintypes.HWND]
user.IsZoomed.argtypes = [wintypes.HWND]
user.IsIconic.argtypes = [wintypes.HWND]
user.IsWindowVisible.argtypes = [wintypes.HWND]
user.GetForegroundWindow.restype = wintypes.HWND
user.SetWindowPos.argtypes = [wintypes.HWND, wintypes.HWND, ctypes.c_int, ctypes.c_int,
                              ctypes.c_int, ctypes.c_int, wintypes.UINT]
windows = []

@ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
def visit(hwnd, _):
    owner = wintypes.DWORD()
    user.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
    title = ctypes.create_unicode_buffer(256)
    user.GetWindowTextW(hwnd, title, 256)
    if owner.value == pid and title.value == 'Linger — isolated chrome check':
        windows.append(hwnd)
    return True

user.EnumWindows(visit, 0)
if len(windows) != 1:
    raise SystemExit('Expected one isolated chrome example window for PID ' + str(pid))
hwnd = windows[0]

def rect():
    value = wintypes.RECT()
    user.GetWindowRect(hwnd, ctypes.byref(value))
    return dict(left=value.left, top=value.top, right=value.right, bottom=value.bottom)

if action in ('restore', 'place'):
    user.ShowWindow(hwnd, 9)
    if action == 'place':
        user.SetWindowPos(hwnd, None, 100, 100, 1500, 975, 0x40)
    user.SetForegroundWindow(hwnd)
elif action in ('drag', 'resize', 'doubleclick'):
    user.ShowWindow(hwnd, 9)
    user.SetForegroundWindow(hwnd)
    # Let Windows' restore animation settle before reading physical hit points.
    time.sleep(.25)
    if not user.IsWindowVisible(hwnd) or user.GetForegroundWindow() != hwnd:
        raise SystemExit('Refusing pointer input: isolated example must be visible and foreground')
    origin = wintypes.POINT(0, 0)
    user.ClientToScreen(hwnd, ctypes.byref(origin))
    if action == 'resize':
        bounds = rect()
        x, y = bounds['right'] - 2, bounds['bottom'] - 2
    else:
        x, y = origin.x + round(float(sys.argv[3])), origin.y + round(float(sys.argv[4]))
    original = wintypes.POINT()
    user.GetCursorPos(ctypes.byref(original))
    try:
        user.SetCursorPos(x, y)
        time.sleep(.1)
        user.mouse_event(2, 0, 0, 0, 0)
        if action == 'doubleclick':
            user.mouse_event(4, 0, 0, 0, 0)
            time.sleep(.08)
            user.mouse_event(2, 0, 0, 0, 0)
        else:
            time.sleep(.15)
            for step in range(1, 13):
                user.SetCursorPos(x + step * 5, y + step * 3)
                time.sleep(.02)
        user.mouse_event(4, 0, 0, 0, 0)
        time.sleep(.2)
    finally:
        user.mouse_event(4, 0, 0, 0, 0)
        user.SetCursorPos(original.x, original.y)

client_origin = wintypes.POINT(0, 0)
user.ClientToScreen(hwnd, ctypes.byref(client_origin))
print(json.dumps(dict(rect=rect(), clientTop=client_origin.y, clientLeft=client_origin.x,
                     visible=bool(user.IsWindowVisible(hwnd)), foreground=user.GetForegroundWindow() == hwnd,
                     captionStyle=bool(user.GetWindowLongW(hwnd, -16) & 0x00C00000),
                     maximized=bool(user.IsZoomed(hwnd)), minimized=bool(user.IsIconic(hwnd)))))
