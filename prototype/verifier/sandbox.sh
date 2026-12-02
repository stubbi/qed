# QED sandbox entry. Usage:  sh sandbox.sh JOB RW_DIR_OR_EMPTY CWD RO_DIR... -- COMMAND...
#
# Runs as root as the first process of fresh pid, network, ipc and mount namespaces (qedlib/verify.py starts it
# through `unshare`). It builds the file system view the untrusted process gets and then hands over to COMMAND,
# which drops to the unprivileged user (prlimit + setpriv, see verify.py).
#
#   /tmp, /var/tmp, /dev/shm, /run/lock   private, empty, gone when the stage ends
#   JOB                                   visible at its own path, read-only
#   RW_DIR_OR_EMPTY                       the one writable directory of this stage (the compile's work directory)
#   RO_DIR...                             toolchain and library directories, read-only whatever their file modes say
#   everything else                       read-only
#
# Any failure stops the stage (set -e). There is no weaker fallback.
set -eu
job=$1; rw=$2; cwd=$3; shift 3
mount --make-rprivate /
exec 9<"$job"
for t in /tmp /var/tmp /dev/shm /run/lock; do
  if [ -d "$t" ] && [ ! -L "$t" ]; then mount -t tmpfs -o nosuid,nodev,mode=1777,size=64m tmpfs "$t"; fi
done
mkdir -p "$job"
mount --no-canonicalize --bind /proc/self/fd/9 "$job"
exec 9<&-
if [ -n "$rw" ]; then mount --bind "$rw" "$rw"; fi
mount -o remount,bind,ro "$job"
while [ "$1" != "--" ]; do
  mount --bind "$1" "$1"
  mount -o remount,bind,ro "$1"
  shift
done
shift
if [ -d /run ]; then mount -o remount,bind,ro /run 2>/dev/null || true; fi
mount -o remount,bind,ro /
cd "$cwd"
exec "$@"
