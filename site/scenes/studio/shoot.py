"""Photographs one Studio window, without the cursor or focus, each time Build.shoot's marker shows a number and disappears.
python shoot.py <process id> <part of the window's title> <out folder> <seconds> [width height]"""
import ctypes, sys, time, os
from ctypes import wintypes as w
from PIL import Image
u, g = ctypes.windll.user32, ctypes.windll.gdi32
u.SetProcessDPIAware()
PID, MARK = int(sys.argv[1]), sys.argv[2]
for f, r, a in ((u.GetWindowDC, w.HDC, [w.HWND]), (g.CreateCompatibleDC, w.HDC, [w.HDC]), (g.CreateCompatibleBitmap, w.HBITMAP, [w.HDC, ctypes.c_int, ctypes.c_int]), (g.SelectObject, w.HGDIOBJ, [w.HDC, w.HGDIOBJ]), (u.PrintWindow, w.BOOL, [w.HWND, w.HDC, w.UINT]), (g.DeleteObject, w.BOOL, [w.HGDIOBJ]), (g.DeleteDC, w.BOOL, [w.HDC]), (u.ReleaseDC, ctypes.c_int, [w.HWND, w.HDC]), (u.SetWindowPos, w.BOOL, [w.HWND, w.HWND, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, w.UINT])):
    f.restype, f.argtypes = r, a
g.GetDIBits.argtypes = [w.HDC, w.HBITMAP, w.UINT, w.UINT, ctypes.c_void_p, ctypes.c_void_p, w.UINT]


def window():
    found = []
    @ctypes.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
    def each(h, _):
        p = w.DWORD(); u.GetWindowThreadProcessId(h, ctypes.byref(p))
        t = ctypes.create_unicode_buffer(400); u.GetWindowTextW(h, t, 400)
        if p.value == PID and MARK in t.value and u.IsWindowVisible(h):
            found.append(h)
        return True
    u.EnumWindows(each, 0)
    assert len(found) == 1, found
    return found[0]


H = window()


def rect():
    r = w.RECT(); u.GetWindowRect(H, ctypes.byref(r)); return r.left, r.top, r.right - r.left, r.bottom - r.top


def size(W, Hh):
    u.SetWindowPos(H, None, 0, 0, W, Hh, 0x2 | 0x4 | 0x10)


def shot():
    _, _, W, Hh = rect()
    dc = u.GetWindowDC(H); m = g.CreateCompatibleDC(dc); b = g.CreateCompatibleBitmap(dc, W, Hh); old = g.SelectObject(m, b)
    u.PrintWindow(H, m, 2)
    head = (ctypes.c_char * 40)(); ctypes.memmove(head, (40).to_bytes(4, "little") + W.to_bytes(4, "little") + (-Hh).to_bytes(4, "little", signed=True) + (1).to_bytes(2, "little") + (32).to_bytes(2, "little") + bytes(24), 40)
    buf = ctypes.create_string_buffer(W * Hh * 4); g.GetDIBits(m, b, 0, Hh, buf, head, 0)
    g.SelectObject(m, old); g.DeleteObject(b); g.DeleteDC(m); u.ReleaseDC(H, dc)
    return Image.frombuffer("RGB", (W, Hh), buf, "raw", "BGRX", 0, 1).copy()


out, limit = sys.argv[3], float(sys.argv[4]); os.makedirs(out, exist_ok=True)
if len(sys.argv) > 6:
    size(int(sys.argv[5]), int(sys.argv[6])); time.sleep(1.5)
seen, end, now = set(), time.time() + limit, None
while time.time() < end:
    im = shot(); r, g, b = im.getpixel((10, im.height - 78))
    if (r, g, b) == (0, 0, 255) and seen:
        break
    if abs(r - 200) < 3 and g % 16 in (7, 8, 9) and b % 16 in (7, 8, 9):
        now = g // 16 * 16 + b // 16
    elif now is not None and (r, g, b) != (200, 0, 0):
        time.sleep(0.12); shot().save(f"{out}/{now:03}.png"); seen.add(now); now = None
    time.sleep(0.02)
print("photographed", len(seen), "missing", sorted(set(range(max(seen, default=-1) + 1)) - seen), "ended", time.time() < end)
