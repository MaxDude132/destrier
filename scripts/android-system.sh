#!/bin/sh
# Lets this Linux (x86_64) run Android programs, for the tests (see
# docs/tools/phones.md): Android's `/system` and its runtime APEX
# (`/apex/com.android.runtime`, Bionic and the dynamic linker), taken from
# the emulator's system image, at the paths Android programs look for them.
# Programs then run as on a phone, on this kernel, which is Android's too.
#
#     sudo scripts/android-system.sh [folder]
#
# The image is unpacked into `folder` (default /opt/android-system), and
# /system is a link to it. Needs curl, unzip, debugfs (e2fsprogs) and
# sgdisk (gdisk).
set -eu

folder=${1:-/opt/android-system}
image=x86_64-34_r04.zip
# Google's SDK repository (sys-img2-3.xml) lists only its SHA-1,
# 5f6a249f9bc3b1b4c459b13ce2eb646c9680bed1: this is of the same file.
sha256=b57f6386af25b0fe5488e77196b43c03778c6760e6f4311611d090391b9cb2b3

mkdir -p "$folder"
cd "$folder"
if [ ! -f system.ext4 ]; then
    curl -sSfL --retry 3 -o image.zip "https://dl.google.com/android/repository/sys-img/android/$image"
    echo "$sha256  image.zip" | sha256sum -c --quiet
    unzip -q -o image.zip x86_64/system.img
    rm image.zip
    # system.img: a GPT disk whose second partition, `super`, holds the
    # dynamic partitions; `system` is the first, an ext4 file system.
    start=$(sgdisk -i 2 x86_64/system.img | sed -n 's/^First sector: \([0-9]*\).*/\1/p')
    dd if=x86_64/system.img of=super.img bs=512 skip="$start" status=none
    rm -r x86_64
    python3 - <<'EOF'
import struct
with open("super.img", "rb") as file:
    data = file.read(64 << 20)
# liblp's metadata: the geometry at 4096, then the metadata at 4096 + 2 * 4096;
# the first ext4 superblock after it is the `system` partition's.
for offset in range(0, len(data) - 2048, 4096):
    if data[offset + 1080:offset + 1082] == b"\x53\xef":
        blocks = struct.unpack("<I", data[offset + 1028:offset + 1032])[0]
        size = 1024 << struct.unpack("<I", data[offset + 1048:offset + 1052])[0]
        print(offset, blocks * size, file=open("system.where", "w"))
        break
EOF
    read -r offset length < system.where
    dd if=super.img of=system.ext4 bs=4096 skip=$((offset / 4096)) count=$((length / 4096)) status=none
    rm super.img system.where
fi
if [ ! -d root/system ]; then
    mkdir -p root
    debugfs -R "rdump /system $folder/root" system.ext4 >/dev/null 2>&1
fi
if [ ! -f /apex/com.android.runtime/bin/linker64 ]; then
    rm -rf apex-runtime
    mkdir -p apex-runtime /apex/com.android.runtime
    (cd apex-runtime && unzip -q -o "$folder/root/system/apex/com.android.runtime.apex" apex_payload.img)
    debugfs -R "rdump / /apex/com.android.runtime" apex-runtime/apex_payload.img >/dev/null 2>&1
    rm -rf apex-runtime
fi
ln -sfn "$folder/root/system" /system
# The dynamic linker's configuration: none, so every library of /system is
# found.
mkdir -p /linkerconfig
touch /linkerconfig/ld.config.txt
echo "Android programs run here: /system -> $folder/root/system"
