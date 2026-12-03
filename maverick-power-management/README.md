# maverick-power-management

Session power policy for Maverick. It runs inside the X session and owns:

- idle detection through the X ScreenSaver extension;
- starting `maverick-lockscreen` after `idle_lock_secs`;
- DPMS blanking after `idle_dpms_secs`;
- lid and low-battery suspend;
- locking before its own suspend and before logind's `PrepareForSleep`;
- backlight adjustment through `/sys/class/backlight`.

PAM and unlock remain in `maverick-lockscreen`. This process only decides when
to lock and when to suspend.

## Usage

```sh
maverick-power-management                 # run the daemon
maverick-power-management --status        # battery, AC, lid, brightness
maverick-power-management --lock          # lock now
maverick-power-management --suspend       # lock, then suspend
maverick-power-management --brightness up
```

Configuration is `$XDG_CONFIG_HOME/maverick/power.toml`; see
[`../examples/power.toml`](../examples/power.toml). Without a file the defaults
lock after 5 minutes, blank after 10 minutes, and suspend on lid or 5% battery.

Install with the session wrapper so it starts and stops with the WM. The wrapper
in `maverick-login/packaging/greetd/maverick-session` looks for the binary and
runs it alongside `maverick`.
