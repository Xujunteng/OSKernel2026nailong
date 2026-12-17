#!/bin/sh
# Print a usable local toolchain name. No match keeps rustup's normal policy.
command -v rustup >/dev/null 2>&1 || exit 0
[ "$(command -v cargo)" -ef "$(command -v rustup)" ] || exit 0
pin=$(awk -F '"' '/^channel *=/ { print $2; exit }' rust-toolchain.toml)
[ -n "$pin" ] || exit 0

# Listing toolchains inside this tree can itself trigger a channel sync.
cd / || exit 0
export RUSTUP_AUTO_INSTALL=0
for tc in $(rustup toolchain list 2>/dev/null | awk '{print $1}'); do
    case "$tc" in
        "$pin"|"$pin"-*) ;;
        stable|stable-*)
            case "$(rustup run "$tc" rustc -V 2>/dev/null)" in
                "rustc $pin "*) ;;
                *) continue ;;
            esac
            ;;
        *) continue ;;
    esac
    root=$(rustup run "$tc" rustc --print sysroot 2>/dev/null) || continue
    [ -x "$root/bin/cargo" ] || continue
    for target in "$@"; do
        ls "$root/lib/rustlib/$target/lib"/libcore-*.rlib >/dev/null 2>&1 || continue 2
    done
    printf '%s\n' "$tc"
    exit 0
done
exit 0
