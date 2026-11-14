---------------------------- MODULE LazyFSCut ----------------------------
EXTENDS Naturals
CONSTANT Mode
VARIABLES phase, daemon, app, kernel, dirty, lazy, backing, pendingSync,
          ack, sealed, cut, observed, fresh
vars == <<phase, daemon, app, kernel, dirty, lazy, backing, pendingSync,
          ack, sealed, cut, observed, fresh>>

\* One overwrite, two volatile caches. Backing means host-visible raw bytes,
\* NOT physical disk durability. pendingSync abstracts an already issued FUSE
\* fsync; SIGSTOP does not cancel it. Partial/torn transaction data is outside
\* this transport model and must be checked by runtime recovery tests.
Init == /\ phase = "running" /\ daemon = TRUE /\ app = "running"
        /\ kernel = 42 /\ dirty = TRUE /\ lazy = 41 /\ backing = 41
        /\ pendingSync \in BOOLEAN /\ ack = FALSE /\ sealed = FALSE
        /\ cut = 41 /\ observed = 0 /\ fresh = FALSE

Writeback == /\ daemon /\ dirty
             /\ lazy' = kernel /\ dirty' = FALSE
             /\ UNCHANGED <<phase, daemon, app, kernel, backing,
                            pendingSync, ack, sealed, cut, observed, fresh>>
Sync == /\ daemon /\ pendingSync /\ ~dirty
        /\ backing' = lazy /\ pendingSync' = FALSE
        /\ UNCHANGED <<phase, daemon, app, kernel, dirty, lazy,
                       ack, sealed, cut, observed, fresh>>
Ack == /\ app = "running" /\ backing = 42 /\ ~pendingSync /\ ~ack
       /\ ack' = TRUE
       /\ UNCHANGED <<phase, daemon, app, kernel, dirty, lazy, backing,
                      pendingSync, sealed, cut, observed, fresh>>
Stop == /\ phase = "running" /\ app = "running"
        /\ app' = "stopped" /\ phase' = "stopped"
        /\ UNCHANGED <<daemon, kernel, dirty, lazy, backing, pendingSync,
                       ack, sealed, cut, observed, fresh>>
\* Fault-triggered SIGKILL may precede the controller's Stop.
AutoKill == /\ phase = "running" /\ daemon
            /\ daemon' = FALSE /\ sealed' = TRUE /\ cut' = backing
            /\ UNCHANGED <<phase, app, kernel, dirty, lazy, backing,
                           pendingSync, ack, observed, fresh>>
KillDaemon == /\ phase = "stopped" /\ Mode # "ClearLive"
              /\ daemon' = FALSE /\ sealed' = TRUE /\ cut' = backing
              /\ phase' = "daemonDead"
              /\ UNCHANGED <<app, kernel, dirty, lazy, backing,
                             pendingSync, ack, observed, fresh>>
\* Incorrectly treating a clear-cache completion as the failure boundary.
ClearLive == /\ phase = "stopped" /\ Mode = "ClearLive" /\ daemon
             /\ lazy' = backing /\ sealed' = TRUE /\ cut' = backing
             /\ phase' = "cleared"
             /\ UNCHANGED <<daemon, app, kernel, dirty, backing,
                            pendingSync, ack, observed, fresh>>
\* Incorrectly sealing at application death while the daemon can still
\* process kernel writeback and an outstanding fsync.
AppFirst == /\ phase = "stopped" /\ Mode = "AppFirst" /\ daemon
            /\ app' = "dead" /\ phase' = "appFirst"
            /\ sealed' = TRUE /\ cut' = backing
            /\ UNCHANGED <<daemon, kernel, dirty, lazy, backing,
                           pendingSync, ack, observed, fresh>>
KillApp == /\ phase = "daemonDead" /\ app = "stopped"
           /\ app' = "dead" /\ phase' = "appDead"
           /\ UNCHANGED <<daemon, kernel, dirty, lazy, backing,
                          pendingSync, ack, sealed, cut, observed, fresh>>
Remount == /\ phase = "appDead"
           /\ fresh' = (Mode # "StaleMount") /\ phase' = "mounted"
           /\ UNCHANGED <<daemon, app, kernel, dirty, lazy, backing,
                          pendingSync, ack, sealed, cut, observed>>
Recover == /\ phase = "mounted"
           /\ observed' = IF fresh THEN backing ELSE kernel
           /\ phase' = "recovered"
           /\ UNCHANGED <<daemon, app, kernel, dirty, lazy, backing,
                          pendingSync, ack, sealed, cut, fresh>>
Next == Writeback \/ Sync \/ Ack \/ Stop \/ AutoKill \/ KillDaemon
        \/ ClearLive \/ AppFirst \/ KillApp \/ Remount \/ Recover
Spec == Init /\ [][Next]_vars
FrozenBacking == sealed => backing = cut
AuthoritativeRead == phase = "recovered" => observed = cut
AcknowledgedSurvives == (ack /\ phase = "recovered") => observed = 42
=============================================================================
