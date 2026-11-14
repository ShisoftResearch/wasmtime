"""Failure-model tests; production log integration lives in Wasmtime's tests."""
import concurrent.futures
import json
from pathlib import Path
import socket
import tempfile
import threading
import unittest
from unittest import mock

from sim.region import Fault, PowerCut, Region, StorageError
from sim.server import NativeHandler, REQUEST, RESPONSE, TCPServer, receive


def u64(value):
    return value.to_bytes(8, 'little')


class PersistenceTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix='cxl-failure-test-')
        self.root = Path(self.temp.name)
        self.region = Region(self.root / 'durable', 256, seed=19, trace=self.root / 'trace.jsonl')

    def tearDown(self):
        self.region.close()
        self.temp.cleanup()

    def test_unflushed_write_lost_but_fenced_write_survives(self):
        r = self.region
        r.store(0, u64(10))
        r.power_cut()
        r.restart()
        self.assertEqual(r.read(0, 8), u64(0))
        r.store(0, u64(20))
        r.writeback(0)
        r.fence()
        r.power_cut()
        r.restart()
        self.assertEqual(r.read(0, 8), u64(20))
        self.assertEqual((self.root / 'durable').read_bytes()[:8], u64(20))

    def test_fence_does_not_writeback_dirty_memory(self):
        r = self.region
        r.store(0, u64(10))
        r.fence()
        r.power_cut()
        r.restart()
        self.assertEqual(r.read(0, 8), u64(0))

    def test_snapshots_keep_flush_then_overwrite_cut(self):
        r = self.region
        r.store(0, u64(10))
        first = r.writeback(0)
        r.store(0, u64(20))
        r.writeback(0)
        r.drain(first, [0])
        r.power_cut()
        r.restart()
        self.assertEqual(r.read(0, 8), u64(10))

    def test_old_snapshot_never_resurrects_after_newer_persistence(self):
        r = self.region
        r.store(0, u64(10))
        old = r.writeback(0, owner=0)
        r.store(0, u64(20))
        new = r.writeback(0, owner=1)
        r.drain(new, [0])
        r.drain(old, [0])
        r.power_cut()
        r.restart()
        self.assertEqual(r.read(0, 8), u64(20))

    def test_equal_bytes_advance_stamp_to_block_aba_resurrection(self):
        r = self.region
        r.store(0, u64(10))
        r.writeback(0)
        r.fence()
        r.store(0, u64(20))
        old = r.writeback(0)
        r.store(0, u64(10))
        new = r.writeback(0)
        r.drain(new, [0])
        r.drain(old, [0])
        r.power_cut()
        r.restart()
        self.assertEqual(r.read(0, 8), u64(10))

    def test_partial_line_preserves_whole_words(self):
        r = self.region
        r.store(0, u64(10) + u64(20))
        request = r.writeback(0)
        r.drain(request, [8])
        r.power_cut()
        r.restart()
        self.assertEqual(r.read(0, 16), u64(0) + u64(20))

    def test_fence_ownership_and_supersession(self):
        r = self.region
        r.store(0, u64(10))
        old = r.writeback(0, owner=0)
        r.store(64, u64(30))
        unrelated = r.writeback(64, owner=2)
        r.store(0, u64(20))
        r.writeback(0, owner=1)
        r.fence(owner=1)
        self.assertIn(old, r.pending)
        self.assertIn(unrelated, r.pending)
        r.fence(owner=0)
        r.power_cut()
        r.restart()
        self.assertEqual(r.read(0, 8), u64(20))
        self.assertEqual(r.read(64, 8), u64(0))

    def test_eviction_can_persist_unflushed_data(self):
        r = self.region
        r.store(0, u64(10))
        for _ in range(100):
            r.random_step()
        r.power_cut()
        r.restart()
        self.assertEqual(r.read(0, 8), u64(10))

    def test_before_and_lost_ack_fence_errors(self):
        for timing, expected in [('before', 0), ('after', 10)]:
            with self.subTest(timing=timing):
                r = self.region
                r.store(64, u64(10))
                r.writeback(64)
                r.arm(Fault('fence', timing=timing))
                with self.assertRaises(StorageError):
                    r.fence()
                r.power_cut()
                r.restart()
                self.assertEqual(r.read(64, 8), u64(expected))

    def test_during_fence_error_allows_partial_completion(self):
        r = self.region
        r.store(0, u64(10) + u64(20))
        r.writeback(0)
        r.arm(Fault('fence', timing='during', units=1))
        with self.assertRaises(StorageError):
            r.fence()
        r.power_cut()
        r.restart()
        self.assertEqual(r.read(0, 16), u64(10) + u64(0))

    def test_unreachable_fault_cut_is_not_silently_reported_successful(self):
        r = self.region
        r.store(0, u64(10))
        r.writeback(0)
        r.arm(Fault('fence', timing='during', units=9))
        with self.assertRaisesRegex(ValueError, 'cut was not reached'):
            r.fence()

    def test_fault_powercut_invalidates_epoch_and_requests(self):
        r = self.region
        epoch = r.epoch
        r.store(0, u64(10))
        r.writeback(0)
        r.arm(Fault('fence', timing='during', units=1, action='powercut'))
        with self.assertRaises(PowerCut):
            r.fence()
        with self.assertRaises(PowerCut):
            r.read(0, 8)
        r.restart()
        with self.assertRaises(PowerCut):
            r.read(0, 8, epoch=epoch)
        self.assertEqual(r.read(0, 8), u64(10))
        self.assertFalse(r.pending)

    def test_every_subset_of_eight_word_line(self):
        for mask in range(256):
            with self.subTest(mask=mask):
                r = Region(self.root / f'subset-{mask}', 64)
                try:
                    words = [u64(i + 1) for i in range(8)]
                    r.store(0, b''.join(words))
                    request = r.writeback(0)
                    selected = [8 * i for i in range(8) if mask & (1 << i)]
                    r.drain(request, selected)
                    r.power_cut()
                    r.restart()
                    expected = b''.join(words[i] if mask & (1 << i) else u64(0)
                                        for i in range(8))
                    self.assertEqual(r.read(0, 64), expected)
                finally:
                    r.close()

    def test_transaction_protocol_seeded_crashes_and_lost_ack(self):
        # A small append/publication oracle, not a substitute for production
        # transaction/GC tests. Distinct immutable bodies and commit markers.
        for seed in range(32):
            for cut in range(13):
                r = Region(self.root / f'tx-{seed}-{cut}', 256, seed=seed)
                acknowledged = set()
                event = 0
                try:
                    for tx in range(2):
                        body, marker = 128 * tx, 128 * tx + 64
                        for operation in [lambda: r.store(body, u64(tx + 10)),
                                          lambda: r.writeback(body), lambda: r.fence(),
                                          lambda: r.store(marker, u64(tx + 1)),
                                          lambda: r.writeback(marker), lambda: r.fence()]:
                            if event == cut:
                                raise PowerCut('scheduled protocol cut')
                            operation()
                            for _ in range(seed % 3):
                                r.random_step()
                            event += 1
                        acknowledged.add(tx)
                except PowerCut:
                    pass
                r.power_cut()
                r.restart()
                for tx in range(2):
                    value = r.read(128 * tx, 8)
                    committed = r.read(128 * tx + 64, 8) == u64(tx + 1)
                    if committed:
                        self.assertEqual(value, u64(tx + 10))
                    if tx in acknowledged:
                        self.assertTrue(committed)
                # A second crash during a recovery attempt keeps the same
                # durable oracle, even with transient recovery writes.
                before = bytes(r.durable)
                r.store(16, u64(99))
                r.power_cut()
                r.restart()
                self.assertEqual(bytes(r.durable), before)
                r.close()

    def test_cas_is_linearizable(self):
        barrier = threading.Barrier(2)
        def compete(value):
            barrier.wait()
            return value, self.region.compare_exchange(0, 0, value)
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            results = list(pool.map(compete, [10, 20]))
        winners = [value for value, old in results if old == 0]
        self.assertEqual(len(winners), 1)
        self.assertEqual(self.region.read(0, 8), u64(winners[0]))

    def test_cas_lost_ack_is_not_rollback(self):
        r = self.region
        r.arm(Fault('cas', timing='after'))
        with self.assertRaises(StorageError):
            r.compare_exchange(0, 0, 10)
        self.assertEqual(r.compare_exchange(0, 0, 20), 10)

    def test_errors_bounds_capacity_and_word_selection(self):
        r = self.region
        for offset, size in [(-1, 8), (256, 1), (255, 2)]:
            with self.assertRaises(ValueError):
                r.read(offset, size)
        with self.assertRaises(ValueError):
            r.compare_exchange(1, 0, 1)
        with self.assertRaises(ValueError):
            r.arm(Fault('cas', timing='during'))
        other = Region(self.root / 'other-capacity', 128)
        other.close()
        with self.assertRaises(ValueError):
            Region(self.root / 'other-capacity', 64)
        request = r.writeback(0)
        with self.assertRaises(ValueError):
            r.drain(request, [0, 0])
        r.store(3, b'')
        self.assertEqual(r.versions, {})

    def test_shadow_io_error_cannot_be_cleared_by_restart(self):
        r = self.region
        r.store(0, u64(10))
        r.writeback(0)
        with mock.patch('sim.region.os.pwrite', side_effect=OSError('host shadow I/O error')):
            with self.assertRaises(StorageError):
                r.fence()
        self.assertTrue(r.status()['poisoned'])
        with self.assertRaises(StorageError):
            r.restart()
        r.power_cut()
        with self.assertRaises(StorageError):
            r.restart()
        with self.assertRaises(StorageError):
            r.read(0, 8)

    def test_failed_constructor_releases_image_and_trace_resources(self):
        path = self.root / 'constructor-image'
        with self.assertRaises(FileNotFoundError):
            Region(path, 64, trace=self.root / 'missing-parent' / 'trace')
        reopened = Region(path, 64)
        reopened.close()
        trace = mock.Mock()
        trace.write.side_effect = OSError('trace write failed')
        trace.close.side_effect = OSError('trace close failed')
        with mock.patch('pathlib.Path.open', return_value=trace):
            with self.assertRaises(OSError):
                Region(path, 64, trace=self.root / 'trace-failure')
        trace.close.assert_called_once()
        reopened = Region(path, 64)
        reopened.close()
        for operation in ['ftruncate', 'fsync', 'pread']:
            failed = self.root / f'constructor-{operation}'
            with mock.patch('sim.region.os.' + operation, side_effect=OSError('initialization failed')):
                with self.assertRaises(OSError):
                    Region(failed, 64)
            # ftruncate may have failed before sizing the file; constructor
            # failure must nevertheless release the inode's exclusive lock.
            from sim import region as implementation
            import os
            fd = os.open(failed, os.O_RDWR)
            try:
                implementation.fcntl.flock(fd, implementation.fcntl.LOCK_EX | implementation.fcntl.LOCK_NB)
            finally:
                os.close(fd)

    def test_shadow_requires_exclusive_backing_ownership_even_via_alias(self):
        alias = self.root / 'alias'
        alias.hardlink_to(self.root / 'durable')
        for path in [self.root / 'durable', alias]:
            with self.assertRaisesRegex(StorageError, 'exclusive ownership'):
                Region(path, 256)

    def test_cold_reopen_discards_pending_snapshots(self):
        r = self.region
        r.store(0, u64(10))
        r.writeback(0)
        r.fence()
        r.store(64, u64(20))
        r.writeback(64)
        r.close()
        self.region = Region(self.root / 'durable', 256)
        self.assertEqual(self.region.read(0, 8), u64(10))
        self.assertEqual(self.region.read(64, 8), u64(0))
        self.assertFalse(self.region.pending)

    def test_repeated_failure_during_recovery_keeps_durable_data(self):
        r = self.region
        r.store(0, u64(10))
        r.writeback(0)
        r.fence()
        for _ in range(10):
            r.power_cut()
            r.restart()
            self.assertEqual(r.read(0, 8), u64(10))
            r.store(64, u64(99))
            r.writeback(64)
        r.power_cut()
        r.restart()
        self.assertEqual(r.read(64, 8), u64(0))

    def test_reproducible_random_schedule(self):
        results = []
        for n in range(2):
            r = Region(self.root / f'run{n}', 256, seed=13, trace=self.root / f'trace{n}')
            for value in range(1, 20):
                r.store(0, u64(value))
                r.writeback(0, owner=value % 2)
                for _ in range(4):
                    r.random_step()
            r.power_cut()
            r.restart()
            results.append((r.read(0, 8), (self.root / f'trace{n}').read_text()))
            r.close()
        self.assertEqual(results[0], results[1])


class NativeProtocolTests(unittest.TestCase):
    def test_native_wire_writeback_fence_cas_error_and_stale_connection(self):
        with tempfile.TemporaryDirectory(prefix='cxl-wire-') as temporary:
            region = Region(Path(temporary) / 'durable', 128)
            lsa = Region(Path(temporary) / 'lsa', 128)
            server = TCPServer(('127.0.0.1', 0), NativeHandler)
            server.region, server.lsa, server.timing_address = region, lsa, None
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                with socket.create_connection(server.server_address, timeout=3) as client:
                    def request(op, address=0, size=8, value=0, expected=0, data=b''):
                        client.sendall(REQUEST.pack(op, address, size, 0, value, expected, data.ljust(64, b'\0')))
                        return RESPONSE.unpack(receive(client, RESPONSE.size))
                    self.assertEqual(request(1, data=u64(10))[0], 0)
                    self.assertEqual(request(4, value=20, expected=10)[2], 10)
                    self.assertEqual(request(14)[0], 0)
                    self.assertEqual(request(5, size=0)[0], 0)
                    self.assertEqual(request(0)[3][:8], u64(20))
                    self.assertEqual(request(99)[0], 1)
                    region.power_cut()
                    region.restart()
                    self.assertEqual(request(0)[0], 2)
                self.assertEqual(region.read(0, 8), u64(20))
            finally:
                server.shutdown()
                server.server_close()
                region.close()
                lsa.close()


if __name__ == '__main__':
    unittest.main(verbosity=2)
