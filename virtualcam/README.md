# PiViz virtual cameras

The webcam drivers behind PiViz's virtual cameras: DirectShow source filters that other software
lists as webcams, and that PiViz feeds.

| Webcam | What PiViz sends | DLLs (64-bit, 32-bit) |
|---|---|---|
| **PiViz Virtual Camera** | the composed picture, 1920 × 1080, 30 or 60 fps | `piviz-vcam.dll`, `piviz-vcam32.dll` |
| **PiViz Raw Webcam** | the real webcam's picture, passed on | `piviz-vcam-raw.dll`, `piviz-vcam-raw32.dll` |

`softcam/` is [softcam](https://github.com/tshino/softcam) by tshino (MIT license, see
`softcam/LICENSE`), taken at commit `fa38d892bd931b761588f9b7641ba49f006953f0`. It includes
Microsoft's DirectShow base classes (`softcam/src/baseclasses`, from Windows-classic-samples, MIT
license). Only the library sources were kept: no tests, examples or Visual Studio 2019 projects.

PiViz's changes, so that its cameras never clash with each other or another softcam-based one:

- `src/softcamcore/PivizIdentity.h` (new): the camera's name, `PiViz Virtual Camera`, or
  `PiViz Raw Webcam` when `PIVIZ_CAMERA_RAW` is defined.
- `src/softcam/softcam.cpp`: one CLSID per camera, `{4E85D5C2-1B15-470B-8B59-14BF90A1C22D}` and
  `{F22A11E5-92A6-4555-884F-9CA4C3DF6AC4}` (raw), and the name from `PivizIdentity.h`.
- `src/softcamcore/DShowSoftcam.cpp`: the same name for the filter and its stream. And a count
  of the frames receivers ask for, in a shared memory of its own (`<name>/Reading`): PiViz only
  produces frames while it moves. softcam's own "connected" state cannot tell, since a program
  that merely keeps the camera open counts as connected.
- `src/softcamcore/FrameBuffer.cpp`: shared memory and mutex names under the camera's name. And
  a takeover: a program that opened the camera (a Stream Deck plugin, a video app left open)
  keeps the shared memory alive after the sender is gone, and softcam then refused every new
  sender until that program closed. A new sender now takes it over when no sender is alive
  (deactivated, or its heartbeat stopped), keeping the frame counter so connected programs go
  on receiving.
- `src/softcam/softcam.vcxproj`: the release DLLs are `piviz-vcam.dll` (64-bit) and
  `piviz-vcam32.dll` (32-bit).

## Building

Needs Visual Studio 2022 or its Build Tools, with *Desktop development with C++*:

```
powershell -ExecutionPolicy Bypass -File virtualcam\build.ps1
```

The script builds the sources as they are (the scene camera), then a copy with
`PIVIZ_CAMERA_RAW` defined (the raw webcam, renamed `piviz-vcam-raw*.dll`). The four DLLs land in
`target\virtualcam` and are copied next to `piviz.exe` in `target\release` and `target\debug`. The
release workflow and the installer take them from `target\virtualcam`.

## Installing

Windows only lists the cameras once the DLLs are registered, which needs administrator rights:
PiViz does it from its panel (**Virtual camera → Install the virtual camera**) by running
`regsvr32` on all four DLLs at once, and the uninstaller undoes it. By hand, from an administrator
prompt:

```
regsvr32 piviz-vcam.dll
regsvr32 piviz-vcam-raw.dll
%SystemRoot%\SysWOW64\regsvr32 piviz-vcam32.dll
%SystemRoot%\SysWOW64\regsvr32 piviz-vcam-raw32.dll
```

Registration records the DLLs' full path: after moving PiViz, register again.
