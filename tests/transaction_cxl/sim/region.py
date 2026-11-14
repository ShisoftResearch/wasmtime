"""Fixed-capacity, eight-byte-atomic persistence domain for failure tests.

Visible memory, writeback snapshots, and durable media are separate. This is
an explicit functional model; transport timing is not a hardware prediction.
"""
from dataclasses import dataclass
import fcntl
import json
import os
from pathlib import Path
import random
import threading

UNIT = 8
LINE = 64


class StorageError(OSError):
    """An injected operation error; execution may already have happened."""


class PowerCut(StorageError):
    """Execution must stop; reconnect only after discarding guest CPU state."""


@dataclass(frozen=True)
class Fault:
    operation: str
    nth: int = 1
    timing: str = 'before'
    units: int = 1
    action: str = 'error'


@dataclass
class Request:
    number: int
    owner: int
    epoch: int
    words: dict


class Region:
    """One fixed region and persistence domain; every method is serialized.

    A store changes coherent visible memory. A writeback captures whole words,
    including the rest of a touched cache line. Drain is word-granular and may
    complete requests out of order. Backing-wide versions prevent stale writes
    from undoing later persistence. Fence covers the issuing owner's requests
    present at entry; it does not flush otherwise dirty memory.
    """

    def __init__(self, path, size, *, seed=0, trace=None):
        if size <= 0 or size % LINE:
            raise ValueError('capacity must be a positive multiple of 64')
        self.path = Path(path)
        self.path.parent.mkdir(parents=True, exist_ok=True)
        fresh = not self.path.exists()
        self.fd = os.open(self.path, os.O_RDWR | (os.O_CREAT | os.O_EXCL if fresh else 0), 0o600)
        self.trace = None
        try:
            try:
                fcntl.flock(self.fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except OSError as error:
                raise StorageError('durable image already in use; exclusive ownership required') from error
            if fresh:
                os.ftruncate(self.fd, size)
                os.fsync(self.fd)
                parent = os.open(self.path.parent, os.O_RDONLY | os.O_DIRECTORY)
                try:
                    os.fsync(parent)
                finally:
                    os.close(parent)
            elif os.fstat(self.fd).st_size != size:
                raise ValueError('existing durable image has different capacity')
            self.size = size
            self.durable = bytearray(os.pread(self.fd, size, 0))
            if len(self.durable) != size:
                raise StorageError('short durable image read')
            self.visible = self.durable.copy()
            self.versions = {}
            self.durable_versions = {}
            self.sequence = 0
            self.request_sequence = 0
            self.pending = {}
            self.epoch = 0
            self.alive = True
            self.poisoned = False
            self.lock = threading.RLock()
            self.rng = random.Random(seed)
            self.seed = seed
            self.fault = None
            self.fault_seen = 0
            self.events = 0
            self.counters = {}
            self.trace_path = Path(trace) if trace else None
            self.trace = self.trace_path.open('a', buffering=1) if self.trace_path else None
            self._record('open', seed=seed, size=size, fresh=fresh)
        except BaseException:
            try:
                if self.trace:
                    self.trace.close()
            finally:
                os.close(self.fd)
                self.fd = None
            raise

    def close(self):
        with self.lock:
            if self.fd is not None:
                os.close(self.fd)
                self.fd = None
            if self.trace:
                self.trace.close()
                self.trace = None

    def _record(self, operation, **fields):
        self.events += 1
        self.counters[operation] = self.counters.get(operation, 0) + 1
        if self.trace:
            self.trace.write(json.dumps(dict(event=self.events, epoch=self.epoch,
                                             operation=operation, **fields), sort_keys=True) + '\n')

    def _check(self, offset=0, size=0, epoch=None):
        if self.poisoned:
            raise StorageError('durable shadow I/O failed; abort experiment and validate image offline')
        if not self.alive or (epoch is not None and epoch != self.epoch):
            raise PowerCut('stale execution epoch: guest must cold restart')
        if offset < 0 or size < 0 or offset + size > self.size:
            raise ValueError('region access out of bounds')

    def arm(self, fault):
        with self.lock:
            if fault.operation not in {'read', 'store', 'writeback', 'fence', 'drain', 'cas'}:
                raise ValueError('unknown fault operation')
            if fault.nth < 1 or fault.units < 1 or fault.timing not in {'before', 'after', 'during'}:
                raise ValueError('invalid fault cut')
            if fault.timing == 'during' and fault.operation not in {'store', 'fence', 'drain'}:
                raise ValueError('during cuts require a multiword store, fence or drain')
            if fault.action not in {'error', 'powercut'}:
                raise ValueError('unknown fault action')
            self.fault = fault
            self.fault_seen = 0
            self._record('arm', fault=vars(fault))

    def _begin(self, operation):
        fault = self.fault
        if fault and fault.operation == operation:
            self.fault_seen += 1
            if self.fault_seen == fault.nth:
                self.fault = None
                self._trip(fault, 'before', 0)
                return fault
        return None

    def _trip(self, fault, timing, units):
        if fault and timing == 'after' and fault.timing == 'during':
            raise ValueError('requested during-operation cut was not reached; invalid scenario')
        if fault and fault.timing == timing and (timing != 'during' or units == fault.units):
            self._record('fault', fault=vars(fault), completed_units=units)
            if fault.action == 'powercut':
                self.power_cut()
                raise PowerCut(f'injected {timing} {fault.operation} power loss')
            raise StorageError(f'injected {timing} {fault.operation}; completion may be uncertain')

    def read(self, offset, size, *, epoch=None):
        with self.lock:
            self._check(offset, size, epoch)
            fault = self._begin('read')
            value = bytes(self.visible[offset:offset + size])
            self._record('read', offset=offset, size=size)
            self._trip(fault, 'after', 0)
            return value

    def store(self, offset, data, *, epoch=None):
        with self.lock:
            self._check(offset, len(data), epoch)
            fault = self._begin('store')
            end = offset + len(data)
            if not data:
                self._trip(fault, 'after', 0)
                return
            for count, word in enumerate(range(offset // UNIT * UNIT, end, UNIT), 1):
                lo, hi = max(offset, word), min(end, word + UNIT)
                self.visible[lo:hi] = data[lo - offset:hi - offset]
                self.sequence += 1
                self.versions[word] = self.sequence
                self._record('store-unit', offset=word, version=self.sequence,
                             data=self.visible[word:word + UNIT].hex())
                self._trip(fault, 'during', count)
            self._record('store', offset=offset, size=len(data))
            self._trip(fault, 'after', 0)

    def compare_exchange(self, offset, expected, desired, *, epoch=None):
        with self.lock:
            self._check(offset, UNIT, epoch)
            if offset % UNIT or not 0 <= expected < 2**64 or not 0 <= desired < 2**64:
                raise ValueError('CAS requires aligned u64 operands')
            fault = self._begin('cas')
            old = int.from_bytes(self.visible[offset:offset + UNIT], 'little')
            if old == expected:
                self.sequence += 1
                self.visible[offset:offset + UNIT] = desired.to_bytes(UNIT, 'little')
                self.versions[offset] = self.sequence
            self._record('cas', offset=offset, expected=expected, desired=desired,
                         old=old, version=self.versions.get(offset, 0))
            self._trip(fault, 'after', 0)
            return old

    def writeback(self, offset, size=1, *, owner=0, epoch=None):
        with self.lock:
            self._check(offset, size, epoch)
            fault = self._begin('writeback')
            if size == 0:
                self._trip(fault, 'after', 0)
                return None
            start = offset // LINE * LINE
            end = min(self.size, (offset + size + LINE - 1) // LINE * LINE)
            words = {w: (self.versions.get(w, 0), bytes(self.visible[w:w + UNIT]))
                     for w in range(start, end, UNIT)}
            self.request_sequence += 1
            number = self.request_sequence
            self.pending[number] = Request(number, owner, self.epoch, words)
            self._record('writeback', request=number, owner=owner, offset=start, size=end - start)
            self._trip(fault, 'after', 0)
            return number

    def _persist_word(self, request, word):
        version, data = request.words[word]
        if version > self.durable_versions.get(word, 0):
            # Only the shadow is authority. The host backing of visible memory
            # is never used to decide what survives a simulated power cut.
            # Equal bytes are already durable. Advance the coherence stamp
            # even then, so an older, different snapshot cannot resurrect.
            if data != self.durable[word:word + UNIT]:
                try:
                    if os.pwrite(self.fd, data, word) != UNIT:
                        raise StorageError('short durable unit write; stop execution')
                    os.fdatasync(self.fd)
                except OSError as error:
                    self.alive = False
                    self.poisoned = True
                    raise StorageError('durable shadow I/O failed; completion uncertain') from error
                self.durable[word:word + UNIT] = data
            self.durable_versions[word] = version
        self._record('persist-unit', request=request.number, owner=request.owner,
                     offset=word, version=version,
                     durable_version=self.durable_versions.get(word, 0),
                     data=self.durable[word:word + UNIT].hex())
        del request.words[word]
        if not request.words:
            del self.pending[request.number]

    def drain(self, number, words=None, *, epoch=None):
        with self.lock:
            self._check(epoch=epoch)
            request = self.pending[number]
            if request.epoch != self.epoch:
                raise PowerCut('old writeback request')
            chosen = list(request.words) if words is None else list(words)
            if len(set(chosen)) != len(chosen) or any(w not in request.words for w in chosen):
                raise ValueError('invalid pending word selection')
            fault = self._begin('drain')
            for count, word in enumerate(chosen, 1):
                self._persist_word(request, word)
                self._trip(fault, 'during', count)
            self._trip(fault, 'after', len(chosen))

    def fence(self, *, owner=0, epoch=None):
        with self.lock:
            self._check(epoch=epoch)
            fault = self._begin('fence')
            watermark = self.request_sequence
            covered = [r for r in self.pending.values() if r.owner == owner and r.number <= watermark]
            count = 0
            for request in covered:
                for word in list(request.words):
                    self._persist_word(request, word)
                    count += 1
                    self._trip(fault, 'during', count)
            self._record('fence', owner=owner, watermark=watermark, completed_units=count)
            self._trip(fault, 'after', count)
            return watermark

    def random_step(self):
        """Permit early eviction and arbitrary writeback-unit completion."""
        with self.lock:
            self._check()
            dirty = [w for w, version in self.versions.items()
                     if version > self.durable_versions.get(w, 0)]
            if dirty and (not self.pending or self.rng.randrange(2)):
                return self.writeback(self.rng.choice(dirty), owner=-1)
            if self.pending:
                number = self.rng.choice(list(self.pending))
                self.drain(number, [self.rng.choice(list(self.pending[number].words))])
            return None

    def power_cut(self):
        with self.lock:
            self._record('powercut', discarded_requests=list(self.pending))
            self.pending.clear()
            self.visible[:] = self.durable
            self.versions = self.durable_versions.copy()
            self.epoch += 1
            self.alive = False
            self.fault = None

    def restart(self):
        """Caller guarantees all guest CPU/process state was discarded first."""
        with self.lock:
            if self.poisoned:
                raise StorageError('poisoned durable shadow cannot restart; validate image offline')
            if self.alive:
                raise ValueError('restart requires a stopped execution epoch')
            self.visible[:] = self.durable
            self.alive = True
            self._record('restart')
            return self.epoch

    def status(self):
        with self.lock:
            return dict(size=self.size, epoch=self.epoch, alive=self.alive, poisoned=self.poisoned, seed=self.seed,
                        events=self.events, counters=self.counters.copy(),
                        pending={str(k): dict(owner=r.owner, words=list(r.words))
                                 for k, r in self.pending.items()})
