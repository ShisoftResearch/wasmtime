# Indexed policy qualification after scan removal

`validation.json` records the complete successful outer qualification for source
commit `432e0e2b52`; `source-commit.json` binds its inputs to that commit.
The run passed 34 commands, 32 expected finite-model outcomes, 13 build profiles,
172 feature/CLI refusals and nine foreign-history checks. The nine-row logging
comparison and 37 commit-crash/62 recovery-crash exits also matched expectations.

The feature command logs/dependency files are in `feature-command-logs.tar.gz`.
Other logs are individually gzip-compressed. JSON report hashes refer to
uncompressed logs. `artifact-hashes.json` hashes the stored artifacts.
The older `evidence/` and `feature-evidence/` directories remain historical and
are not evidence that the removed scan policy is still available.
