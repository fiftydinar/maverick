# maverick-login

A greetd greeter that shares `maverick-ui` with the window manager.

## greetd setup

Install:

- `/usr/bin/maverick-login`
- `/usr/bin/maverick-login-greeter`
- `/usr/bin/maverick-session`
- `/usr/share/xsessions/maverick.desktop`
- `/etc/greetd/config.toml` from `packaging/greetd/config.toml`

The greeter user needs access to the DRM and input devices because `starty`
runs yserver directly:

```sh
usermod -aG video,input greeter
```

`starty` must be installed by the yserver package. Both the greeter and the
session are wrapped in `starty`, so each one owns the VT for its lifetime.

The greeter reads sessions from `/usr/share/xsessions` and starts the selected
`Exec=` through greetd. It does not handle power management; that belongs to
`maverick-power-management`.

## Background

The greeter reads `[wallpaper]` from `/etc/maverick/config.toml`, falling back
to `/etc/maverick/wallpaper.toml` or the theme background. Use
`[login.wallpaper]` for a greeter-only background:

```toml
[login.wallpaper]
image = "/usr/share/backgrounds/login.jpg"
scaling = "zoom"
```

Only the base image/color/gradient and scaling are used; workspace and output
overrides do not apply to a one-surface greeter. For nested previews:

```sh
MAVERICK_WALLPAPER_CONFIG=$HOME/.config/maverick/config.toml \
    ./target/release/maverick-login
```
