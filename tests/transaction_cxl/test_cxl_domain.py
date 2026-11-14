"""CXL domain contracts; strict application admission compares saved health first."""
import json
import os
from pathlib import Path
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest import mock
import uuid

from sim.cxl_region import CxlRegion
from sim.region import PowerCut, StorageError
from sim.server import NativeHandler, REQUEST, RESPONSE, TCPServer, receive


class CxlDomainTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix='cxl-domain-')
        self.path = Path(self.temp.name) / 'media'
        self.region = CxlRegion(self.path, 128)

    def tearDown(self):
        self.region.close()
        self.temp.cleanup()

    def accept(self, data=b'accepted', offset=0):
        self.region.store(offset, data)
        self.region.writeback(offset, len(data))
        self.region.fence()

    def reopen(self):
        self.region.close()
        self.region = CxlRegion(self.path, 128)
        return self.region

    def test_ack_is_protected_not_media_and_normal_gpf_preserves(self):
        self.accept()
        self.assertEqual(self.region.durable[:8], b'accepted')
        self.assertEqual(self.path.read_bytes()[:8], bytes(8))
        self.region.store(64, b'CPU-only')
        self.region.power_cut()
        self.region.restart()
        self.assertEqual(self.region.read(0, 8), b'accepted')
        self.assertEqual(self.region.read(64, 8), bytes(8))
        self.assertEqual(self.region.get_health()['dsc'], 0)
        self.assertEqual(self.reopen().read(0, 8), b'accepted')

    def test_failed_gpf_sticky_health_rejects_original_manifest(self):
        baseline = self.region.get_health()
        self.accept()
        self.region.power_cut(gpf=False, units=0)
        self.region.restart()
        self.assertEqual(self.region.read(0, 8), bytes(8))
        for _ in range(3):
            health = self.reopen().get_health()
            self.assertEqual(health['image_uuid'], baseline['image_uuid'])
            self.assertNotEqual(health['dsc'], baseline['dsc'])
            self.assertEqual(health['dsc'], 1)
            self.assertTrue(health['failed'])
            self.region.complete_gpf()  # Cannot rebaseline a failed device.

    def test_failed_gpf_prefix_and_stale_epoch(self):
        self.accept(b'first---second--')
        old = self.region.epoch
        self.region.power_cut(gpf=False, units=1)
        self.assertEqual(self.region.epoch, old + 1)
        self.region.restart()
        self.assertEqual(self.region.read(0, 16), b'first---' + bytes(8))
        with self.assertRaises(PowerCut):
            self.region.read(0, 8, epoch=old)

    def test_normal_shutdown_explicitly_drains_and_disarms(self):
        self.accept()
        self.region.set_shutdown_state(False)
        identity = self.region.get_health()['image_uuid']
        health = self.reopen().get_health()
        self.assertEqual((health['dsc'], health['armed']), (0, False))
        self.assertEqual(health['device_id'], identity)
        self.assertEqual(self.region.read(0, 8), b'accepted')

    def test_service_loss_while_armed_records_failure_before_reopen(self):
        # A subprocess abruptly exits without any shutdown/close notification.
        self.region.close()
        script = '''
import os, sys
from sim.cxl_region import CxlRegion
r = CxlRegion(sys.argv[1], 128)
r.store(0, b'accepted')
r.writeback(0, 8)
r.fence()
os._exit(0)
'''
        env = dict(os.environ, PYTHONDONTWRITEBYTECODE='1')
        env['PYTHONPATH'] = str(Path(__file__).resolve().parent)
        subprocess.run([sys.executable, '-c', script, str(self.path)], env=env,
                       check=True, timeout=20)
        health = self.reopen().get_health()
        self.assertEqual((health['dsc'], health['armed'], health['failed']), (1, False, True))
        self.assertEqual(self.region.read(0, 8), bytes(8))
        self.assertEqual(self.reopen().get_health()['dsc'], 1)

    def test_missing_corrupt_unknown_health_fail_closed(self):
        self.region.close()
        health_path = self.region.health_path
        original = health_path.read_text()
        for replacement in (None, '{', '{}', original.replace('"version": 1', '"version": 9')):
            if replacement is None:
                health_path.unlink()
            else:
                health_path.write_text(replacement)
            with self.assertRaises(StorageError):
                CxlRegion(self.path, 128)
        health_path.write_text(original)
        self.region = CxlRegion(self.path, 128)

    def test_explicit_stock_bootstrap_never_overwrites_existing_health(self):
        stock = self.path.parent / 'stock'
        stock.write_bytes(b'stock---' + bytes(120))
        with self.assertRaises(StorageError):
            CxlRegion(stock, 128)
        region = CxlRegion(stock, 128, bootstrap=True)
        try:
            self.assertEqual(region.read(0, 8), b'stock---')
        finally:
            region.close()
        with self.assertRaises(StorageError):
            CxlRegion(stock, 128, bootstrap=True)

    def test_capacity_and_exclusive_ownership(self):
        with self.assertRaises(StorageError):
            CxlRegion(self.path, 128)
        self.region.close()
        with self.assertRaises(ValueError):
            CxlRegion(self.path, 256)
        health = json.loads(self.region.health_path.read_text())
        health['capacity'] = 64
        self.region.health_path.write_text(json.dumps(health))
        with self.assertRaises(StorageError):
            CxlRegion(self.path, 128)

    def test_failed_gpf_health_precedes_media_and_io_failure_stays_rejected(self):
        self.accept()
        def media_failure(*args):
            persisted = json.loads(self.region.health_path.read_text())
            self.assertEqual(persisted['dsc'], 1)
            self.assertTrue(persisted['failed'])
            raise OSError('injected media failure')
        with mock.patch('sim.cxl_region.os.pwrite', side_effect=media_failure):
            with self.assertRaises(StorageError):
                self.region.power_cut(gpf=False, units=1)
        with self.assertRaises(StorageError):
            self.region.get_health()
        self.assertGreaterEqual(self.reopen().get_health()['dsc'], 1)
        self.assertEqual(self.region.read(0, 8), bytes(8))

    def test_native_health_wire_and_shutdown_notification(self):
        server = TCPServer(('127.0.0.1', 0), NativeHandler)
        server.region = self.region
        server.timing_address = None
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            with socket.create_connection(server.server_address, timeout=5) as sock:
                def call(op, value=0):
                    sock.sendall(REQUEST.pack(op, 0, 0, 0, value, 0, bytes(64)))
                    return RESPONSE.unpack(receive(sock, RESPONSE.size))
                self.assertEqual(call(16, 1)[0], 0)
                status, _, _, data = call(15)
                self.assertEqual(status, 0)
                count, dirty, identity = struct.unpack('<QB16s', data[:25])
                self.assertEqual((count, dirty), (0, 1))
                self.assertEqual(identity, uuid.UUID(self.region.get_health()['image_uuid']).bytes)
                self.assertEqual(call(16, 2)[0], 1)
                self.accept()
                self.assertEqual(call(17)[0], 0)
                self.assertEqual(self.path.read_bytes()[:8], b'accepted')
                self.assertEqual(struct.unpack('<QB16s', call(15)[3][:25])[:2], (0, 0))
        finally:
            server.shutdown()
            server.server_close()
            worker.join(timeout=5)


if __name__ == '__main__':
    unittest.main()
