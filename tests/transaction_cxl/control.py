#!/usr/bin/env python3
"""Send one JSON command to a running CXL persistence controller."""
import argparse
import json
import socket

p = argparse.ArgumentParser(description=__doc__)
p.add_argument('socket')
p.add_argument('command', help='JSON object with operation=status/arm/drain/step/powercut/restart')
a = p.parse_args()
command = json.loads(a.command)
with socket.socket(socket.AF_UNIX) as client:
    client.settimeout(10)
    client.connect(a.socket)
    client.sendall((json.dumps(command) + '\n').encode())
    response = client.makefile('r').readline()
    print(response, end='')
    raise SystemExit(0 if json.loads(response)['ok'] else 1)
