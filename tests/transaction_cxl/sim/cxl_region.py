"""Protected CXL domain, with independent sticky health and lagging media.

``bootstrap=True`` imports an independently verified clean stock filesystem.
It is provisioning only, BEFORE creating any application; never use it during
recovery. Existing health is never replaced or rebaselined. The image file is
media; inherited ``durable`` is the accepted protected image, not CPU cache.
"""
import json
import os
import tempfile
import uuid

from .region import Region, StorageError, UNIT


class CxlRegion(Region):
    def __init__(self, path, size, *, bootstrap=False, **kwargs):
        from pathlib import Path
        image = Path(path)
        existing = image.exists()
        self.health_path = Path(str(image) + '.health.json')
        super().__init__(path, size, **kwargs)
        try:
            if self.health_path.exists():
                if bootstrap or not existing:
                    raise StorageError('health exists: bootstrap/replacement forbidden')
                self.health = json.loads(self.health_path.read_text())
                self._validate_health()
            else:
                if existing and not bootstrap:
                    raise StorageError('existing CXL image has missing health; recovery rejected')
                self.health = dict(version=1, image_uuid=str(uuid.uuid4()),
                                   capacity=size, dsc=0, armed=False, failed=False)
                self._save_health()
            self.media = self.durable.copy()
            if self.health['armed']:
                # No completed hardware GPF was observed before service loss.
                if self.health['dsc'] == 2**64 - 1:
                    raise StorageError('DSC exhausted; recovery rejected')
                self.health['dsc'] += 1
                self.health['failed'] = True
                self.health['armed'] = False
                self._save_health()
        except BaseException as error:
            self.close()
            if isinstance(error, (ValueError, TypeError, KeyError)):
                raise StorageError('corrupt or unknown CXL health; recovery rejected') from error
            raise

    def _validate_health(self):
        h = self.health
        if (not isinstance(h, dict) or set(h) != {
                'version', 'image_uuid', 'capacity', 'dsc', 'armed', 'failed'}
                or type(h['version']) is not int or h['version'] != 1
                or type(h['capacity']) is not int or h['capacity'] != self.size
                or type(h['dsc']) is not int or not 0 <= h['dsc'] < 2**64
                or type(h['armed']) is not bool or type(h['failed']) is not bool
                or h['failed'] != (h['dsc'] != 0)
                or type(h['image_uuid']) is not str
                or str(uuid.UUID(h['image_uuid'])) != h['image_uuid']):
            raise StorageError('invalid CXL health; recovery rejected')

    def _save_health(self):
        temporary = None
        try:
            with tempfile.NamedTemporaryFile(mode='w', dir=self.path.parent,
                                             prefix=self.health_path.name + '.',
                                             delete=False) as stream:
                temporary = stream.name
                json.dump(self.health, stream, sort_keys=True)
                stream.flush()
                os.fsync(stream.fileno())
            os.replace(temporary, self.health_path)
            temporary = None
            parent = os.open(self.path.parent, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(parent)
            finally:
                os.close(parent)
        except OSError as error:
            self.poisoned = True
            self.alive = False
            raise StorageError('CXL health persistence failed; stop execution') from error
        finally:
            if temporary is not None:
                os.unlink(temporary)

    def get_health(self):
        with self.lock:
            if self.poisoned:
                raise StorageError('CXL health unavailable')
            return dict(self.health, shutdown_state=self.health['armed'],
                        device_id=self.health['image_uuid'])

    def set_shutdown_state(self, armed):
        """True arms dirty shutdown tracking; False completes a normal GPF."""
        if type(armed) is not bool:
            raise ValueError('shutdown state must be boolean')
        with self.lock:
            self._check()
            if not armed:
                self.complete_gpf()
            elif not self.health['armed']:
                self.health['armed'] = True
                self._save_health()

    def _begin(self, operation):
        # Persist arming before allowing even CPU writes. Close is deliberately
        # not a clean shutdown: only an explicit hardware GPF makes it clean.
        if operation in {'store', 'cas', 'writeback', 'fence', 'drain'}:
            self.set_shutdown_state(True)
        return super()._begin(operation)

    def _persist_word(self, request, word):
        version, data = request.words[word]
        if version > self.durable_versions.get(word, 0):
            self.durable[word:word + UNIT] = data
            self.durable_versions[word] = version
        self._record('protected-unit', request=request.number, offset=word,
                     version=version, data=data.hex())
        del request.words[word]
        if not request.words:
            del self.pending[request.number]

    def complete_gpf(self, success=True, units=None):
        """Drain accepted data only. Failed GPF retains an address-order prefix.

        ``units`` counts eight-byte media words, including unchanged words.
        Sticky DSC is persisted BEFORE any failed-GPF media changes.
        """
        with self.lock:
            self._check()
            if type(success) is not bool or (units is not None and
                    (type(units) is not int or not 0 <= units <= self.size // UNIT)):
                raise ValueError('invalid GPF selection')
            if success and units is not None:
                raise ValueError('successful GPF must drain all accepted data')
            if not success:
                if self.health['dsc'] == 2**64 - 1:
                    self.poisoned = True
                    raise StorageError('DSC exhausted')
                self.health['dsc'] += 1
                self.health['failed'] = True
                self._save_health()
            length = self.size if success else (units or 0) * UNIT
            try:
                if length and os.pwrite(self.fd, self.durable[:length], 0) != length:
                    raise StorageError('short GPF media write')
                os.fdatasync(self.fd)
                self.media[:length] = self.durable[:length]
            except OSError as error:
                self.poisoned = True
                self.alive = False
                raise StorageError('GPF media persistence failed') from error
            # Failed protected data is no longer authority; subsequent clean
            # shutdowns must not resurrect it or clear the earlier DSC.
            if not success:
                self.durable[:] = self.media
                self.durable_versions.clear()
            self.health['armed'] = False
            self._save_health()
            self._record('gpf', success=success, units=length // UNIT)
            if not success:
                super().power_cut()
            return self.get_health()

    def power_cut(self, gpf=True, units=None):
        with self.lock:
            self.complete_gpf(success=gpf, units=units)
            self.durable[:] = self.media
            if self.alive:
                super().power_cut()

    def status(self):
        with self.lock:
            return dict(super().status(), profile='cxl', health=self.get_health())
