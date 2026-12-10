#!/usr/bin/env bash
# Download the face models into models/ (not in git) and check them.
# YuNet (face detection, MIT) and SFace (face recognition, Apache-2.0),
# both from https://github.com/opencv/opencv_zoo.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p models
# shasum on macOS; sha256sum where it is missing (Git Bash on Windows).
if command -v shasum >/dev/null; then sha256() { shasum -a 256 "$@"; }; else sha256() { sha256sum "$@"; }; fi
fetch() {
  local path="$1" sum="$2" file
  file="models/$(basename "$path")"
  if [ -f "$file" ] && echo "$sum  $file" | sha256 -c --status; then return; fi
  curl -sSfL -o "$file.part" "https://github.com/opencv/opencv_zoo/raw/main/models/$path"
  echo "$sum  $file.part" | sha256 -c --status || { echo "checksum mismatch for $file" >&2; rm -f "$file.part"; exit 1; }
  mv "$file.part" "$file"
}
fetch face_detection_yunet/face_detection_yunet_2023mar.onnx 8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4
fetch face_recognition_sface/face_recognition_sface_2021dec.onnx 0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79
echo "Face models ready in models/"
