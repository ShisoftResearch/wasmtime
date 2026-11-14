#!/usr/bin/env python3
"""Local CXLMemSim-wire persistence service and JSON failure controller.

Existing packed READ/WRITE/FAA/CAS/FENCE/LSA operations are supported. Opcode
14 is the qualified QEMU writeback extension; 18 snapshots exact NT ranges. Native wire currently uses one
execution context; use the Python API for multicore persistence schedules.
"""
import argparse
import json
import os
from pathlib import Path
import socket
import socketserver
import struct
import threading
import uuid

from .region import Fault, PowerCut, Region, StorageError
from .cxl_region import CxlRegion

REQUEST = struct.Struct('<BQQQQQ64s')
RESPONSE = struct.Struct('<BQQ64s')


def receive(sock, size):
    chunks = bytearray()
    while len(chunks) < size:
        chunk = sock.recv(size - len(chunks))
        if not chunk:
            if chunks:
                raise ConnectionError('truncated protocol frame')
            return None
        chunks.extend(chunk)
    return bytes(chunks)


class NativeHandler(socketserver.BaseRequestHandler):
    def handle(self):
        region = self.server.region
        epoch = region.epoch
        timing = None
        try:
            if self.server.timing_address:
                timing = socket.create_connection(self.server.timing_address, timeout=5)
            self.request.settimeout(30)
            while True:
                raw = receive(self.request, REQUEST.size)
                if raw is None:
                    break
                op, address, size, timestamp, value, expected, payload = REQUEST.unpack(raw)
                latency, old, data = 0, 0, b''
                try:
                    if size > 64 and op not in {5}:
                        raise ValueError('native request exceeds one cache line')
                    # Optional CXLMemSim supplies timing responses;
                    # only our shadow determines simulated crash durability.
                    if timing and op in {0, 1, 3, 4, 5}:
                        timing.sendall(raw)
                        timing_response = receive(timing, RESPONSE.size)
                        if timing_response is None:
                            raise ConnectionError('timing simulator disconnected')
                        status, latency, _, _ = RESPONSE.unpack(timing_response)
                        if status:
                            raise StorageError('timing simulator rejected request')
                    if op == 0:
                        data = region.read(address, size, epoch=epoch)
                    elif op == 1:
                        region.store(address, payload[:size], epoch=epoch)
                    elif op == 3:
                        with region.lock:
                            old = int.from_bytes(region.read(address, 8, epoch=epoch), 'little')
                            region.compare_exchange(address, old, (old + value) % 2**64, epoch=epoch)
                    elif op == 4:
                        old = region.compare_exchange(address, expected, value, epoch=epoch)
                    elif op == 5:
                        region.fence(owner=0, epoch=epoch)
                    elif op == 14:
                        region.writeback(address, size, owner=0, epoch=epoch)
                    elif op == 18:
                        if not isinstance(region, CxlRegion):
                            raise ValueError('NT acceptance requires CXL profile')
                        region.nt_accept(address, size, owner=0, epoch=epoch)
                    elif op in {15, 16, 17}:
                        if not isinstance(region, CxlRegion):
                            raise ValueError('health requires CXL profile')
                        with region.lock:
                            region._check(epoch=epoch)
                            if op == 15:
                                health = region.get_health()
                                data = struct.pack('<QB16s', health['dsc'],
                                                   health['armed'],
                                                   uuid.UUID(health['image_uuid']).bytes)
                            elif op == 16:
                                if value not in {0, 1}:
                                    raise ValueError('shutdown state must be 0 or 1')
                                region.set_shutdown_state(bool(value))
                            else:
                                region.complete_gpf()
                    elif op in {6, 7}:
                        # Label storage is a separate setup/control-plane
                        # domain, eagerly durable in this initial profile.
                        lsa = self.server.lsa
                        address &= 0x0000FFFFFFFFFFFF
                        if op == 6:
                            data = lsa.read(address, size)
                        else:
                            lsa.store(address, payload[:size])
                            lsa.writeback(address, size)
                            lsa.fence()
                    else:
                        raise ValueError('unsupported native operation')
                    self.request.sendall(RESPONSE.pack(0, latency, old, data.ljust(64, b'\0')))
                except (ValueError, StorageError, KeyError) as error:
                    with region.lock:
                        region._record('native-error', opcode=op, message=str(error))
                    self.request.sendall(RESPONSE.pack(2 if isinstance(error, PowerCut) else 1, 0, 0, bytes(64)))
                    if isinstance(error, PowerCut):
                        break
        except (ConnectionError, OSError):
            # Disconnect is an error, never permission to fall back to a
            # different device image. The patched QEMU must fail closed too.
            pass
        finally:
            if timing:
                timing.close()


class ControlHandler(socketserver.StreamRequestHandler):
    def handle(self):
        for line in self.rfile:
            try:
                command = json.loads(line)
                region = self.server.region
                op = command['operation']
                if op == 'status':
                    result = region.status()
                elif op in {'get_health', 'set_shutdown_state', 'complete_gpf'}:
                    if not isinstance(region, CxlRegion):
                        raise ValueError('health requires CXL profile')
                    if op == 'get_health':
                        result = region.get_health()
                    elif op == 'set_shutdown_state':
                        region.set_shutdown_state(command['armed'])
                        result = region.get_health()
                    else:
                        if command.get('success', True) is False and command.get('execution_stopped') is not True:
                            raise ValueError('caller must stop and discard guest CPU state first')
                        result = region.complete_gpf(command.get('success', True),
                                                     command.get('units'))
                elif op == 'arm':
                    region.arm(Fault(**command['fault']))
                    result = region.status()
                elif op == 'drain':
                    region.drain(command['request'], command.get('words'))
                    result = region.status()
                elif op == 'step':
                    region.random_step()
                    result = region.status()
                elif op in {'powercut', 'restart'}:
                    if command.get('execution_stopped') is not True:
                        raise ValueError('caller must stop and discard guest CPU state first')
                    if op == 'powercut':
                        if isinstance(region, CxlRegion):
                            region.power_cut(gpf=command.get('gpf', True),
                                             units=command.get('units'))
                        else:
                            region.power_cut()
                    else:
                        region.restart()
                    result = region.status()
                else:
                    raise ValueError('unknown controller operation')
                reply = dict(ok=True, result=result)
            except (KeyError, ValueError, StorageError) as error:
                reply = dict(ok=False, error=str(error))
            self.wfile.write((json.dumps(reply) + '\n').encode())
            self.wfile.flush()


class TCPServer(socketserver.ThreadingTCPServer):
    daemon_threads = True
    allow_reuse_address = True


class UnixServer(socketserver.ThreadingUnixStreamServer):
    daemon_threads = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--image', required=True, type=Path)
    parser.add_argument('--capacity', type=int, default=512 * 1024**2)
    parser.add_argument('--port', type=int, default=9999)
    parser.add_argument('--control', required=True, type=Path)
    parser.add_argument('--trace', required=True, type=Path)
    parser.add_argument('--seed', type=int, default=0)
    parser.add_argument('--timing-port', type=int, help='optional CXLMemSim on localhost')
    parser.add_argument('--profile', choices=['generic', 'cxl'], default='generic')
    parser.add_argument('--bootstrap-cxl', '--initialize-cxl-health', action='store_true',
                        help='import verified clean stock filesystem BEFORE application creation; never recovery')
    args = parser.parse_args()
    if args.bootstrap_cxl and args.profile != 'cxl':
        parser.error('--bootstrap-cxl requires --profile=cxl')
    # Do not delete an existing socket: it may belong to another active run.
    region_type = CxlRegion if args.profile == 'cxl' else Region
    options = dict(bootstrap=args.bootstrap_cxl) if args.profile == 'cxl' else {}
    region = region_type(args.image, args.capacity, seed=args.seed, trace=args.trace, **options)
    lsa = None
    created_control = False
    try:
        lsa = Region(Path(str(args.image) + '.lsa'), 2 * 1024**2)
        with TCPServer(('127.0.0.1', args.port), NativeHandler) as native:
            native.region, native.lsa = region, lsa
            native.timing_address = ('127.0.0.1', args.timing_port) if args.timing_port else None
            with UnixServer(str(args.control), ControlHandler) as controller:
                created_control = True
                os.chmod(args.control, 0o600)
                controller.region = region
                worker = threading.Thread(target=controller.serve_forever, daemon=True)
                worker.start()
                print(json.dumps(dict(port=native.server_address[1], control=str(args.control),
                                      profile=args.profile if args.profile == 'cxl' else
                                      'explicit-writeback, eight-byte-atomic, native-single-context',
                                      lsa_profile='separate-eager-labels',
                                      health=region.get_health() if args.profile == 'cxl' else None)), flush=True)
                try:
                    native.serve_forever()
                finally:
                    controller.shutdown()
    finally:
        region.close()
        if lsa is not None:
            lsa.close()
        # Only unlink the socket created by this run.
        if created_control and args.control.exists():
            args.control.unlink()


if __name__ == '__main__':
    main()
