#!/bin/sh
# Embedded in the application. Arguments are passed directly, including paths with spaces.
set -eu
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
action=$1
work=$2
target=$3
staged="$work/Veloce.app"

# Cleanup and replacement are confined to the private sibling directory created by prepare().
[ "$(dirname "$work")" = "$(dirname "$target")" ] && [ -d "$work" ] && [ ! -L "$work" ] || exit 2
case "$(basename "$work")" in .veloce-update-?*) ;; *) exit 2 ;; esac
case "$target" in /*.app) ;; *) exit 2 ;; esac

if [ "$action" = stage ]; then
    version=$4
    stat -f '%d:%i:%m' "$target" > "$work/original"
    if [ "$(plutil -extract CFBundleShortVersionString raw "$target/Contents/Info.plist")" != "$5" ]; then
        echo '当前安装的版本已改变，请重新打开 Veloce 后检查更新' >&2
        exit 1
    fi
    mount=$(mktemp -d "${TMPDIR:-/tmp}/veloce-mount.XXXXXXXX")
    mounted=false
    cleanup_mount() {
        if [ "$mounted" = true ]; then
            hdiutil detach -quiet "$mount" || hdiutil detach -quiet -force "$mount" || return 1
        fi
        rmdir "$mount"
    }
    trap cleanup_mount EXIT
    hdiutil attach -readonly -nobrowse -quiet -mountpoint "$mount" "$work/update.dmg"
    mounted=true
    ditto "$mount/Veloce.app" "$staged"
    plist="$staged/Contents/Info.plist"
    if [ "$(plutil -extract CFBundleIdentifier raw "$plist")" != dev.fastvibe.veloce ] ||
       [ "$(plutil -extract CFBundleShortVersionString raw "$plist")" != "$version" ] ||
       [ "$(plutil -extract CFBundleExecutable raw "$plist")" != veloce ]; then
        echo '安装包的应用标识或版本不匹配' >&2
        exit 1
    fi
    host_arch=$(uname -m)
    lipo -verify_arch "$host_arch" "$staged/Contents/MacOS/veloce"
    codesign --verify --deep --strict "$staged"
    # A Developer ID installation must continue to be signed by the same team.
    signing=$(codesign -dv --verbose=4 "$target" 2>&1)
    team=$(printf '%s\n' "$signing" | sed -n 's/^TeamIdentifier=//p')
    if [ -n "$team" ] && [ "$team" != 'not set' ]; then
        codesign --verify -R="anchor apple generic and certificate leaf[subject.OU] = \"$team\"" "$staged"
    fi
    exit 0
fi

[ "$action" = install ] || exit 2
pid=$4
[ -d "$staged" ] && [ -s "$work/original" ] || exit 1
backup="$work/previous.app"
lock="$target.update-lock"
locked=false
cleanup_install() {
    if [ "$locked" = true ]; then
        if [ -d "$backup" ] && [ ! -e "$target" ]; then mv "$backup" "$target"; fi
        rm -f "$lock"
    fi
    # If rollback itself failed, keep the backup for recovery.
    if [ ! -e "$backup" ]; then rm -rf "$work"; fi
}
trap cleanup_install EXIT
trap 'exit 1' HUP INT TERM
# Do not replace a running instance if shutdown was cancelled or hung.
i=0
while kill -0 "$pid" 2>/dev/null; do
    [ "$i" -lt 300 ] || exit 1
    sleep 0.2
    i=$((i + 1))
done
shlock -p "$$" -f "$lock" || exit 1
locked=true
[ "$(stat -f '%d:%i:%m' "$target")" = "$(cat "$work/original")" ] || exit 1
if ! mv "$target" "$backup"; then
    open -n "$target" || true
    osascript -e 'display notification "无法替换当前应用，请从 GitHub Release 手动安装。" with title "Veloce 软件更新"' || true
    exit 1
fi
if mv "$staged" "$target"; then
    if open -n "$target"; then
        rm -rf "$backup"
        exit 0
    fi
    mv "$target" "$staged"
fi
mv "$backup" "$target"
open -n "$target" || true
osascript -e 'display notification "安装失败，已恢复之前的版本。" with title "Veloce 软件更新"' || true
exit 1
