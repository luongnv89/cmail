#!/usr/bin/env python3
"""Print a process's AT-SPI accessibility tree, as Orca would read it: role, then name and description.

Usage: atspi_tree.py PID  (needs python3-gi and gir1.2-atspi-2.0)
Turns accessibility on for the session bus, as starting a screen reader does.
"""
import sys

import gi
gi.require_version('Atspi', '2.0')
from gi.repository import Atspi, Gio, GLib  # noqa: E402

Gio.bus_get_sync(Gio.BusType.SESSION).call_sync(
    'org.a11y.Bus', '/org/a11y/bus', 'org.freedesktop.DBus.Properties', 'Set',
    GLib.Variant('(ssv)', ('org.a11y.Status', 'IsEnabled', GLib.Variant('b', True))), None, 0, -1, None)


def show(node, depth):
    texts = [repr(text) for text in (node.get_name(), node.get_description()) if text]
    print('  ' * depth + ' '.join([node.get_role_name(), *texts]))
    for index in range(node.get_child_count()):
        show(node.get_child_at_index(index), depth + 1)


desktop = Atspi.get_desktop(0)
for index in range(desktop.get_child_count()):
    app = desktop.get_child_at_index(index)
    if app and app.get_process_id() == int(sys.argv[1]):
        show(app, 0)
