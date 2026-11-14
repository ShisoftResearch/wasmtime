#!/usr/bin/env python3
"""Run an explicitly named patched counter command; preserve QMP errors verbatim."""
import argparse
import json
import socket


def query(path, command, arguments):
    with socket.socket(socket.AF_UNIX) as sock:
        sock.settimeout(5)
        sock.connect(str(path))
        stream = sock.makefile('rwb')
        greeting = json.loads(stream.readline())
        def execute(name, args):
            stream.write((json.dumps({'execute':name,'arguments':args,'id':name})+'\n').encode())
            stream.flush()
            while True:
                response = json.loads(stream.readline())
                if response.get('id') == name: return response
        capabilities = execute('qmp_capabilities', {})
        result = execute(command, arguments)
        return {'greeting':greeting,'capabilities':capabilities,'response':result}


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('socket')
    parser.add_argument('command')
    parser.add_argument('--arguments', default='{}')
    args = parser.parse_args()
    print(json.dumps(query(args.socket,args.command,json.loads(args.arguments)),indent=2))
