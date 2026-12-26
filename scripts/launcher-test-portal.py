#!/usr/bin/env python3
"""launcher-test-portal.py: the desktop's portal as launcher-test.sh needs it. It gives every shortcut Meta+Alt+Space,
prints each call, and on SIGUSR1 says that the first shortcut was pressed. Like the real one, it answers only who asked."""
import signal

import gi

gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib

NAME, PATH = "org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop"
SHORTCUTS = "org.freedesktop.portal.GlobalShortcuts"
INTERFACES = f"""<node>
<interface name="org.freedesktop.host.portal.Registry">
  <method name="Register"><arg type="s" direction="in"/><arg type="a{{sv}}" direction="in"/></method>
</interface>
<interface name="{SHORTCUTS}">
  <method name="CreateSession"><arg type="a{{sv}}" direction="in"/><arg type="o" direction="out"/></method>
  <method name="BindShortcuts"><arg type="o" direction="in"/><arg type="a(sa{{sv}})" direction="in"/><arg type="s" direction="in"/>
    <arg type="a{{sv}}" direction="in"/><arg type="o" direction="out"/></method>
</interface></node>"""
bound = []


def call(bus, sender, _path, _interface, method, arguments, invocation):
    print(method, arguments.print_(False), flush=True)
    if method == "Register":
        return invocation.return_value(None)
    program = sender[1:].replace(".", "_")
    if method == "CreateSession":
        results = {"session_handle": GLib.Variant("s", f"{PATH}/session/{program}/test")}
    else:
        session, shortcuts, _parent, _options = arguments.unpack()
        given = [(name, {"trigger_description": GLib.Variant("s", "Meta+Alt+Space")}) for name, _ in shortcuts]
        results = {"shortcuts": GLib.Variant("a(sa{sv})", given)}
        bound[:] = [sender, session, shortcuts[0][0]]
    request = f"{PATH}/request/{program}/{method}"
    invocation.return_value(GLib.Variant("(o)", (request,)))
    answer = GLib.Variant("(ua{sv})", (0, results))
    bus.emit_signal(sender, request, "org.freedesktop.portal.Request", "Response", answer)


def press(bus):
    sender, session, name = bound
    bus.emit_signal(sender, PATH, SHORTCUTS, "Activated", GLib.Variant("(osta{sv})", (session, name, 0, {})))
    return True


def serve(bus, _name):
    for interface in Gio.DBusNodeInfo.new_for_xml(INTERFACES).interfaces:
        bus.register_object(PATH, interface, call, None, None)
    GLib.unix_signal_add(GLib.PRIORITY_DEFAULT, signal.SIGUSR1, press, bus)


Gio.bus_own_name(Gio.BusType.SESSION, NAME, Gio.BusNameOwnerFlags.NONE, serve, lambda *_: print("ready", flush=True), None)
GLib.MainLoop().run()
