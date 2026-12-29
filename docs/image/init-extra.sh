# Gondolin appends this to the guest init. It runs as root at every boot,
# before the guest accepts commands.

# The image's kmod cannot read the gzip-compressed modules of Gondolin's Alpine
# kernel. Decompress them once; the change persists on the task disk.
if [ -n "$(find /lib/modules -name '*.ko.gz' -print -quit 2>/dev/null)" ]; then
  # Keep the originals until a stop can no longer leave partial modules.
  find /lib/modules -name '*.ko.gz' -exec gunzip -kf {} +
  depmod -a
  sync
  find /lib/modules -name '*.ko.gz' -delete
fi

# dockerd needs the cgroup filesystem.
if ! mountpoint -q /sys/fs/cgroup; then
  mount -t cgroup2 cgroup2 /sys/fs/cgroup || true
fi

# Start Docker like a regular host. dockerd keeps running in the background.
if command -v dockerd > /dev/null 2>&1; then
  setsid dockerd > /var/log/dockerd.log 2>&1 < /dev/null &
fi

# /dev/kvm appears only when the task sets devices.kvm = true. AFL++ Nyx
# mode needs KVM's VMware backdoor.
modprobe kvm enable_vmware_backdoor=1 2>/dev/null || true
modprobe kvm_intel 2>/dev/null || modprobe kvm_amd 2>/dev/null || true
