#!/bin/bash
# Repair / upgrade the watchable desktop on an existing theuth cloud node.
# Run as root; safe and idempotent to run repeatedly (preserves existing user config edits).
set -euo pipefail

if [ "$(id -u)" -ne 0 ]; then
	echo "repair-desktop: must run as root" >&2
	exit 1
fi
if ! id -u engine >/dev/null 2>&1; then
	echo "repair-desktop: user engine not found" >&2
	exit 1
fi

apt-get update -q
DEBIAN_FRONTEND=noninteractive apt-get install -y -q --no-install-recommends \
	tigervnc-standalone-server tigervnc-tools openbox websockify dbus-x11 x11-utils \
	xdg-utils fonts-dejavu-core x11-xserver-utils tint2 xterm

install -d -o engine -g engine -m 0755 /home/engine/.config /home/engine/.config/openbox /home/engine/.config/tint2

written=0
if [ ! -e /home/engine/.config/openbox/autostart ]; then
	cat >/home/engine/.config/openbox/autostart <<'EOF'
#!/bin/sh
xsetroot -solid '#1e222a'
xsetroot -cursor_name left_ptr
tint2 &
EOF
	chown engine:engine /home/engine/.config/openbox/autostart
	chmod 0755 /home/engine/.config/openbox/autostart
	written=$((written + 1))
fi
if [ ! -e /home/engine/.config/openbox/menu.xml ]; then
	cat >/home/engine/.config/openbox/menu.xml <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<openbox_menu xmlns="http://openbox.org/3.4/menu">
  <menu id="root-menu" label="Openbox">
    <item label="Terminal">
      <action name="Execute">
        <command>xterm</command>
      </action>
    </item>
    <separator />
    <item label="Reconfigure">
      <action name="Reconfigure" />
    </item>
    <item label="Restart">
      <action name="Restart" />
    </item>
  </menu>
</openbox_menu>
EOF
	chown engine:engine /home/engine/.config/openbox/menu.xml
	chmod 0644 /home/engine/.config/openbox/menu.xml
	written=$((written + 1))
fi
if [ ! -e /home/engine/.config/tint2/tint2rc ]; then
	cat >/home/engine/.config/tint2/tint2rc <<'EOF'
# Minimal top panel for theuth cloud-node desktop
rounded = 0
border_width = 0
background_color = #161920 100
border_color = #2e3440 100

rounded = 3
border_width = 1
background_color = #2e3440 100
border_color = #4c566a 100

rounded = 3
border_width = 1
background_color = #3b4252 100
border_color = #88c0d0 100

panel_items = PTC
panel_size = 100% 28
panel_margin = 0 0
panel_padding = 4 2 4
panel_background_id = 1
panel_position = top center horizontal
panel_layer = top
panel_monitor = all
strut_policy = follow_size
autohide = 0

button = new
button_text = Terminal
button_tooltip = Open xterm
button_lclick_command = xterm
button_font = DejaVu Sans 9
button_font_color = #eceff4 100
button_padding = 8 2
button_background_id = 2

taskbar_mode = single_desktop
taskbar_padding = 4 0 4
taskbar_background_id = 0
task_text = 1
task_icon = 0
task_maximum_size = 200 24
task_padding = 6 2 4
task_font = DejaVu Sans 9
task_font_color = #d8dee9 100
task_active_font_color = #eceff4 100
task_background_id = 2
task_active_background_id = 3
mouse_left = toggle_iconify
mouse_middle = close

time1_format = %H:%M
time1_font = DejaVu Sans 9
clock_font_color = #e5e9f0 100
clock_padding = 8 2
clock_background_id = 0
EOF
	chown engine:engine /home/engine/.config/tint2/tint2rc
	chmod 0644 /home/engine/.config/tint2/tint2rc
	written=$((written + 1))
fi

tmpdir=$(mktemp -d)
trap 'rm -rf "$tmpdir"' EXIT

cat >"$tmpdir/theuth-xvnc.service" <<'EOF'
[Unit]
Description=theuth desktop: Xtigervnc :0 (RFB on localhost:5900)

[Service]
User=engine
Group=engine
Environment=HOME=/home/engine
ExecStart=/usr/bin/Xtigervnc :0 -rfbauth /home/engine/.vnc/passwd -geometry 1440x900 -depth 24 -localhost -AcceptSetDesktopSize -AlwaysShared -ac
Nice=-5
CPUWeight=200
Restart=always
RestartSec=1

[Install]
WantedBy=multi-user.target
EOF

cat >"$tmpdir/theuth-wm.service" <<'EOF'
[Unit]
Description=theuth desktop: openbox on DISPLAY=:0
After=theuth-xvnc.service
Requires=theuth-xvnc.service

[Service]
User=engine
Group=engine
Environment=DISPLAY=:0 HOME=/home/engine
WorkingDirectory=/home/engine
ExecStartPre=/bin/sh -c 'for n in $$(seq 100); do xdpyinfo -display :0 >/dev/null 2>&1 && exit 0; sleep 0.1; done; exit 1'
ExecStart=/usr/bin/dbus-launch --exit-with-session openbox-session
Restart=always
RestartSec=2

[Install]
WantedBy=multi-user.target
EOF

cat >"$tmpdir/theuth-websockify.service" <<'EOF'
[Unit]
Description=theuth desktop: websockify 127.0.0.1:6080 -> localhost:5900 (reached over the mesh only)
After=theuth-xvnc.service

[Service]
User=engine
Group=engine
ExecStart=/usr/bin/websockify 127.0.0.1:6080 localhost:5900
Nice=-5
CPUWeight=200
Restart=always
RestartSec=1

[Install]
WantedBy=multi-user.target
EOF

cat >"$tmpdir/10-priority.conf" <<'EOF'
[Service]
Nice=5
CPUWeight=50
EOF
vcpus=$(nproc 2>/dev/null || echo 0)
engine_cpu_quota=''
if [ "$vcpus" -gt 0 ] && [ "$vcpus" -le 2 ]; then
	engine_cpu_quota="$((vcpus * 75))%"
	printf 'CPUQuota=%s\n' "$engine_cpu_quota" >>"$tmpdir/10-priority.conf"
fi

xvnc_changed=0
if ! cmp -s "$tmpdir/theuth-xvnc.service" /etc/systemd/system/theuth-xvnc.service 2>/dev/null; then
	install -m 0644 "$tmpdir/theuth-xvnc.service" /etc/systemd/system/theuth-xvnc.service
	xvnc_changed=1
fi

wm_changed=0
if ! cmp -s "$tmpdir/theuth-wm.service" /etc/systemd/system/theuth-wm.service 2>/dev/null; then
	install -m 0644 "$tmpdir/theuth-wm.service" /etc/systemd/system/theuth-wm.service
	wm_changed=1
fi

websockify_changed=0
if ! cmp -s "$tmpdir/theuth-websockify.service" /etc/systemd/system/theuth-websockify.service 2>/dev/null; then
	install -m 0644 "$tmpdir/theuth-websockify.service" /etc/systemd/system/theuth-websockify.service
	websockify_changed=1
fi

priority_changed=0
if ! cmp -s "$tmpdir/10-priority.conf" /etc/systemd/system/theuth-engine.service.d/10-priority.conf 2>/dev/null; then
	install -d -m 0755 /etc/systemd/system/theuth-engine.service.d
	install -m 0644 "$tmpdir/10-priority.conf" /etc/systemd/system/theuth-engine.service.d/10-priority.conf
	priority_changed=1
fi

systemctl daemon-reload
engine_priority_applied=0
if [ "$priority_changed" -eq 1 ] && systemctl is-active --quiet theuth-engine.service; then
	systemctl set-property --runtime theuth-engine.service CPUWeight=50 "CPUQuota=${engine_cpu_quota}"
	engine_pid=$(systemctl show -p MainPID --value theuth-engine.service 2>/dev/null || echo 0)
	if [ -n "$engine_pid" ] && [ "$engine_pid" -gt 0 ] 2>/dev/null; then
		renice -n 5 -p "$engine_pid" >/dev/null
	fi
	engine_priority_applied=1
fi
if [ "$xvnc_changed" -eq 1 ]; then
	systemctl restart theuth-xvnc.service
fi
if [ "$websockify_changed" -eq 1 ]; then
	systemctl restart theuth-websockify.service
fi
systemctl restart theuth-wm.service

echo "repair-desktop: done (configs_written=${written}, xvnc_restarted=${xvnc_changed}, wm_unit_updated=${wm_changed}, websockify_restarted=${websockify_changed}, engine_priority_updated=${priority_changed}, engine_priority_applied=${engine_priority_applied}, wm_restarted=1)"
