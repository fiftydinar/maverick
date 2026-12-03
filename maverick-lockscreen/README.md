# maverick-lockscreen

A PAM-authenticated X11 lock screen that shares the WM's theme and wallpaper.

## Install

```sh
install -Dm755 target/release/maverick-lockscreen /usr/bin/maverick-lockscreen
install -Dm644 packaging/pam.d/maverick-lockscreen /etc/pam.d/maverick-lockscreen
```

The PAM file includes `system-auth`, which is available on Fedora and Arch
derivatives. Adjust it for other PAM layouts.

Bind it from the session, for example:

```toml
[[keys]]
keys = "super+alt+l"
action = "spawn:maverick-lockscreen"
```

## Background

The lock screen uses the same `[wallpaper]` table as the WM from
`~/.config/maverick/config.toml`, falling back to `/etc/maverick/config.toml`.
Use `[lock.wallpaper]` to replace only the lock background:

```toml
[lock.wallpaper]
image = "/home/user/Pictures/lock.jpg"
scaling = "zoom"
```

Only fields present in the override are replaced. For a nested preview:

```sh
MAVERICK_WALLPAPER_CONFIG=$HOME/.config/maverick/config.toml \
    ./target/release/maverick-lockscreen --preview
```

`--preview` does not grab input or call PAM; Esc exits. Without `--preview` the
process grabs the keyboard and pointer and stays locked until PAM succeeds.

DPMS, suspend, brightness and battery policy are not implemented here; that is
the job of the separate `maverick-power-management` component.
