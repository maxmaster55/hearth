"""Joins stdin/stdout to a TCP port. Run inside the Hermes container by
hearth-agent@.service, once per connection, because the Hermes API listens on
the container's own loopback only."""
import os
import socket
import sys
import threading

line = socket.create_connection(("127.0.0.1", int(sys.argv[1])), timeout=10)
line.settimeout(None)


def upstream():
    while data := os.read(0, 65536):
        line.sendall(data)
    os._exit(0)  # hearthd hung up


threading.Thread(target=upstream, daemon=True).start()
while data := line.recv(65536):
    while data:
        data = data[os.write(1, data):]
