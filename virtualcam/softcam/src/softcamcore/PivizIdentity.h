#pragma once

// PiViz: which of PiViz's two virtual cameras this build is. By default the scene ("PiViz
// Virtual Camera"); with PIVIZ_CAMERA_RAW defined (virtualcam/build.ps1 does it), the webcam's own
// picture passed through ("PiViz Raw Webcam"). Each has its own name, CLSID (softcam.cpp) and
// shared memory, so both can be installed and run side by side. Receivers also count the frames
// they ask for in PIVIZ_CAMERA_NAME "/Reading" (DShowSoftcam.cpp), which PiViz watches, and say
// so with protocol version 3 (FrameBuffer.cpp).

#ifdef PIVIZ_CAMERA_RAW
#define PIVIZ_CAMERA_NAME "PiViz Raw Webcam"
#else
#define PIVIZ_CAMERA_NAME "PiViz Virtual Camera"
#endif

#define PIVIZ_WIDE_(x) L##x
// The name as a wide string literal.
#define PIVIZ_WIDE(x) PIVIZ_WIDE_(x)
