#!/bin/sh
# 在 Alpine 容器里跑，由 build.sh 叫起：/in 下是软件包清单和编好的 runode-vm-guest，成品打成 tar.xz 写到标准输出。
set -eu
arch=$1
# 标准输出只留给成品，别的话都走标准错误。
exec 3>&1 1>&2
apk add -q --no-cache erofs-utils xz kmod cpio

root=/work/root
out=/work/out
initrd=/work/initrd
mkdir -p $root/etc/apk/keys $out $initrd/modules
cp /etc/apk/repositories $root/etc/apk/
cp -L "/usr/share/apk/keys/$arch/"* $root/etc/apk/keys/
# 目标架构可能和这里不一样，安装脚本跑不起来；它们做的事下面自己补上。
# 虚拟机跑不了的那种架构的程序由它跑；它是静态的，容器里也用得上。
case $arch in aarch64) qemu=qemu-x86_64 ;; *) qemu=qemu-aarch64 ;; esac
grep -v "^#" /in/packages | xargs apk --arch "$arch" --root $root --initdb --no-scripts --no-cache -q add $qemu
apk --root $root list --installed 2>/dev/null | sort >$out/packages.txt

# busybox 的命令链接，本来是安装脚本建的。
busybox --list-full | while read -r path; do
  [ -e "$root/$path" ] || [ -L "$root/$path" ] || {
    mkdir -p "$root/$(dirname "$path")"
    ln -s /bin/busybox "$root/$path"
  }
done

# arm64 的内核是会自己解压的 EFI 程序，虚拟机要的是里面那份原样的。头里偏移 8 起是两个小端的 32 位数：压缩内容
# 从哪里开始、有多长。
kernel=$root/boot/vmlinuz-virt
if [ "$arch" = aarch64 ]; then
  field() { od -An -tu4 -j"$1" -N4 $kernel | tr -d ' '; }
  tail -c +$(($(field 8) + 1)) $kernel | head -c "$(field 12)" | gunzip >$out/kernel
else
  cp $kernel $out/kernel
fi

release=$(ls $root/lib/modules)
modules=$root/lib/modules/$release
# 虚拟机里没有的硬件。
rm -rf $root/boot "$modules/kernel/sound" "$modules/kernel/drivers/gpu" "$modules/kernel/drivers/usb" \
  "$modules/kernel/drivers/media" "$modules/kernel/drivers/infiniband" "$modules/kernel/drivers/hid"
rm -f "$modules/vmlinuz"
rm -rf $root/var/cache/apk $root/lib/apk $root/etc/apk
depmod -b $root "$release"

# 换到真正的根之前要用的模块，按依赖的先后。
for module in virtio_blk erofs ext4 overlay; do
  modprobe -d $root -S "$release" --show-depends $module | while read -r verb path _; do
    [ "$verb" = insmod ] || continue
    name=$(basename "$path" .gz)
    [ -e "$initrd/modules/$name" ] && continue
    case $path in *.gz) gunzip -c "$path" ;; *) cat "$path" ;; esac >"$initrd/modules/$name"
    echo "$name" >>$initrd/modules/order
  done
done
install -m 755 /in/guest $initrd/init
mkdir -p $initrd/proc $initrd/sys $initrd/dev $initrd/root $initrd/lower $initrd/upper
(cd $initrd && find . | sort | cpio -o -H newc --owner 0:0 2>/dev/null | gzip -9) >$out/initrd

# 这些是挂载点，或者开机时往里写的目录。
rm -f $root/sbin/init
mkdir -p $root/data $root/rosetta $root/opt/runode
# 时间戳都写成同一个，同样的内容做出来的镜像才一样。不压缩：外面整个用 xz 压，下载更小，开机也不用解。
mkfs.erofs -T0 --all-root $out/root.erofs $root >/dev/null
du -h $out/* 
tar -C $out -cf - kernel initrd root.erofs packages.txt | xz -T0 -9 >&3
