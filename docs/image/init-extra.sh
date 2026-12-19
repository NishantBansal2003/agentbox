# Gondolin appends this to the guest init. It runs as root at every boot,
# before the guest accepts commands.

# Debian's kmod cannot read the gzip-compressed modules of Gondolin's Alpine
# kernel. Decompress them once; the change persists on the task disk.
if [ -n "$(find /lib/modules -name '*.ko.gz' -print -quit 2>/dev/null)" ]; then
  find /lib/modules -name '*.ko.gz' -exec gunzip -f {} +
  depmod -a
fi

# dockerd needs the cgroup filesystem.
if ! mountpoint -q /sys/fs/cgroup; then
  mount -t cgroup2 cgroup2 /sys/fs/cgroup || true
fi

# /dev/kvm appears only when the task sets devices.kvm = true.
modprobe kvm_intel 2>/dev/null || modprobe kvm_amd 2>/dev/null || true
