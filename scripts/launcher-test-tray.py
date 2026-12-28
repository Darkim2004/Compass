#!/usr/bin/env python3
"""launcher-test-tray.py [handover]: the desktop's tray as launcher-test.sh needs it. With handover, the first icon
is registered with a tray that gives its name to another one before it answers. Commands on its standard input: click,
choose LABEL (the item of the icon's menu that begins with it) and menu, which prints one line, the tooltip and the
labels, a disabled one in brackets."""
import sys
import threading

import gi

gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib

NAME, PATH = "org.kde.StatusNotifierWatcher", "/StatusNotifierWatcher"
ITEM, MENU = "org.kde.StatusNotifierItem", "com.canonical.dbusmenu"
WATCHER = f"""<node><interface name="{NAME}">
  <method name="RegisterStatusNotifierItem"><arg type="s" direction="in"/></method>
  <property name="IsStatusNotifierHostRegistered" type="b" access="read"/>
</interface></node>"""
DBUS = ("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus")
icon = {"name": None}
hands_over = {"next": "handover" in sys.argv}


def say(*words):
    print(*words, flush=True)


def tray(number):
    """One more tray on a connection of its own, so that a second one can take the name from the first."""
    flags = Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
    address = Gio.dbus_address_get_for_bus_sync(Gio.BusType.SESSION)
    bus = Gio.DBusConnection.new_for_address_sync(address, flags)

    def call(_bus, _sender, _path, _interface, _method, arguments, invocation):
        if hands_over["next"]:
            hands_over["next"] = False
            bus.call_sync(*DBUS, "ReleaseName", GLib.Variant("(s)", (NAME,)), None, 0, -1)
            tray(number + 1)
            say("handed over by", number)
        else:
            icon["name"] = arguments.unpack()[0]
            say("registered with", number)
        invocation.return_value(None)

    interface = Gio.DBusNodeInfo.new_for_xml(WATCHER).interfaces[0]
    bus.register_object(PATH, interface, call, lambda *_: GLib.Variant("b", True), None)
    bus.call_sync(*DBUS, "RequestName", GLib.Variant("(su)", (NAME, 4)), None, 0, -1)
    trays.append(bus)


def ask(path, interface, method, arguments=None):
    return trays[0].call_sync(icon["name"], path, interface, method, arguments, None, 0, 5000).unpack()


def item(name):
    return ask("/StatusNotifierItem", "org.freedesktop.DBus.Properties", "Get", GLib.Variant("(ss)", (ITEM, name)))[0]


def entries():
    root = ask(item("Menu"), MENU, "GetLayout", GLib.Variant("(iias)", (0, -1, [])))[1]
    return [(number, properties) for number, properties, _ in root[2]]


def obey(line):
    command, _, rest = line.strip().partition(" ")
    if command == "click":
        ask("/StatusNotifierItem", ITEM, "Activate", GLib.Variant("(ii)", (0, 0)))
    elif command == "choose":
        number = next(number for number, about in entries() if about.get("label", "").startswith(rest))
        ask(item("Menu"), MENU, "Event", GLib.Variant("(isvu)", (number, "clicked", GLib.Variant("i", 0), 0)))
    elif command == "menu":
        labels = [about.get("label", "-") for _, about in entries()]
        enabled = [about.get("enabled", True) for _, about in entries()]
        shown = [label if on else f"[{label}]" for label, on in zip(labels, enabled)]
        say("menu:", " | ".join([item("ToolTip")[2], *shown]))
    return False


def listen():
    for line in sys.stdin:
        GLib.idle_add(obey, line)


trays = []
tray(1)
say("ready")
threading.Thread(target=listen, daemon=True).start()
GLib.MainLoop().run()
