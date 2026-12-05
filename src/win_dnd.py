"""Nativní podpora přetažení složek/souborů myší (Drag & Drop) ve Windows přes Win32 WM_DROPFILES."""

from __future__ import annotations

import ctypes
import sys
import tkinter as tk
from ctypes import wintypes
from pathlib import Path
from typing import Callable, List

WM_DROPFILES = 0x0233
GWLP_WNDPROC = -4

# Udržujeme globální reference na ctypes callbacky, aby je nesmazal garbage collector
_ACTIVE_HOOKS: list = []


def enable_windows_dropfiles(root: tk.Tk, on_drop_paths: Callable[[List[Path]], None]) -> bool:
    """Aktivuje Drag & Drop z Průzkumníka Windows přímo na okno aplikace (64-bit i 32-bit Windows)."""
    if sys.platform != "win32":
        return False

    try:
        user32 = ctypes.windll.user32
        shell32 = ctypes.windll.shell32

        is_64 = ctypes.sizeof(ctypes.c_void_p) == 8
        LONG_PTR = ctypes.c_int64 if is_64 else ctypes.c_long
        WNDPROC = ctypes.WINFUNCTYPE(LONG_PTR, wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM)

        SetWindowLongPtr = user32.SetWindowLongPtrW if is_64 else user32.SetWindowLongW
        SetWindowLongPtr.argtypes = [wintypes.HWND, ctypes.c_int, WNDPROC]
        SetWindowLongPtr.restype = LONG_PTR

        CallWindowProc = user32.CallWindowProcW
        CallWindowProc.argtypes = [LONG_PTR, wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
        CallWindowProc.restype = LONG_PTR

        shell32.DragAcceptFiles.argtypes = [wintypes.HWND, wintypes.BOOL]
        shell32.DragQueryFileW.argtypes = [wintypes.HANDLE, wintypes.UINT, wintypes.LPWSTR, wintypes.UINT]
        shell32.DragQueryFileW.restype = wintypes.UINT
        shell32.DragFinish.argtypes = [wintypes.HANDLE]

        root.update_idletasks()
        inner_hwnd = root.winfo_id()
        top_hwnd = user32.GetParent(inner_hwnd) or inner_hwnd

        old_proc_holder = {"proc": LONG_PTR(0)}

        def _wnd_proc(hwnd, msg, wparam, lparam):
            if msg == WM_DROPFILES:
                hdrop = wintypes.HANDLE(wparam)
                try:
                    count = shell32.DragQueryFileW(hdrop, 0xFFFFFFFF, None, 0)
                    dropped: List[Path] = []
                    for i in range(count):
                        length = shell32.DragQueryFileW(hdrop, i, None, 0)
                        buf = ctypes.create_unicode_buffer(length + 2)
                        shell32.DragQueryFileW(hdrop, i, buf, length + 1)
                        if buf.value:
                            dropped.append(Path(buf.value))
                finally:
                    shell32.DragFinish(hdrop)

                if dropped:
                    root.after(0, lambda paths=dropped: on_drop_paths(paths))
                return 0

            return CallWindowProc(old_proc_holder["proc"], hwnd, msg, wparam, lparam)

        cb = WNDPROC(_wnd_proc)
        prev = SetWindowLongPtr(top_hwnd, GWLP_WNDPROC, cb)
        if not prev:
            return False
        old_proc_holder["proc"] = LONG_PTR(prev)
        shell32.DragAcceptFiles(top_hwnd, True)
        _ACTIVE_HOOKS.append((cb, old_proc_holder))
        return True
    except Exception:
        return False
