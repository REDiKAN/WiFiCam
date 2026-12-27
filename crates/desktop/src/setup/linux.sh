# Выполняется приложением от имени root (см. setup/linux.rs), вручную запускать не нужно.
# $1: camera — установить и включить камеру v4l2loopback; remove — убрать; decoder — FFmpeg.
# Код возврата объясняет ошибку, тексты для пользователя — в linux.rs.
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH LC_ALL=C DEBIAN_FRONTEND=noninteractive
exec </dev/null
options=/etc/modprobe.d/wificam.conf
autoload=/etc/modules-load.d/wificam.conf
kernel=$(uname -r)

# install_packages <Arch> <Debian> <Fedora>
install_packages() {
    if command -v pacman >/dev/null; then
        pacman -S --noconfirm --needed $1 || exit 12
    elif command -v apt-get >/dev/null; then
        apt-get update
        apt-get install -y $2 || exit 12
    elif command -v dnf >/dev/null; then
        dnf install -y $3 || exit 12
    else
        exit 14
    fi
}

case "$1" in
camera)
    [ -d "/lib/modules/$kernel" ] || exit 15
    if grep -rsl --exclude=wificam.conf '^options[[:space:]]\+v4l2loopback' /etc/modprobe.d >/dev/null; then
        exit 10
    fi
    if ! modinfo v4l2loopback >/dev/null 2>&1; then
        base=$(cat "/lib/modules/$kernel/pkgbase" 2>/dev/null || echo linux)
        install_packages "v4l2loopback-dkms $base-headers" \
            "v4l2loopback-dkms linux-headers-$kernel" \
            "akmod-v4l2loopback kernel-devel-$kernel"
        if command -v akmods >/dev/null; then akmods --kernels "$kernel"; fi
        modinfo v4l2loopback >/dev/null 2>&1 || exit 15
    fi
    if grep -q '^v4l2loopback ' /proc/modules; then
        modprobe -r v4l2loopback || exit 11
    fi
    mkdir -p /etc/modprobe.d /etc/modules-load.d
    # exclusive_caps=1: без него браузеры и Discord не считают устройство камерой
    echo 'options v4l2loopback card_label="WiFiCam Virtual Camera" exclusive_caps=1' >"$options" || exit 16
    echo v4l2loopback >"$autoload" || exit 16
    modprobe v4l2loopback || exit 13
    ;;
remove)
    rm -f "$options" "$autoload" || exit 16
    if grep -q '^v4l2loopback ' /proc/modules; then
        modprobe -r v4l2loopback || exit 11
    fi
    ;;
decoder)
    install_packages ffmpeg ffmpeg ffmpeg
    ;;
*) exit 2 ;;
esac
exit 0
