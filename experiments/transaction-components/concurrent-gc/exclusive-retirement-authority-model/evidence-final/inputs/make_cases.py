#!/usr/bin/env python3
"""Generate explicit safe, fault and reachability configurations."""
import json
from pathlib import Path
root=Path(__file__).resolve().parent
cases=[]
def case(name,mode='Cached',restricted=True,fault='None',mutation='Any',n=2,expect='pass',invariant='Safety',pending=False,errors=1):
    config=f'''SPECIFICATION Spec
CHECK_DEADLOCK FALSE
CONSTANTS
  Mode = "{mode}"
  Restricted = {str(restricted).upper()}
  PendingWrites = {str(pending).upper()}
  Fault = "{fault}"
  Mutation = "{mutation}"
  N = {n}
  MaxErrors = {errors}
INVARIANT {invariant}
'''
    if expect=='pass': config+='INVARIANT SemanticAgreement\n'
    (root/(name+'.cfg')).write_text(config)
    cases.append(dict(name=name,module='RetirementAuthority.tla',expect=expect,invariant=invariant))
for mode in ('Full','Head','Cached'):
    case('Safe'+mode,mode=mode)
case('SafeCached3',n=3,errors=2)
case('SafeLegacyCleanPrimary',mode='Full',restricted=False)
for mode,mutation,inv in [('Head','Carrier','Safety'),('Head','NewHead','Safety'),('Cached','Carrier','Safety'),('Cached','NewHead','Safety'),('Cached','Seal','Safety'),('Cached','Envelope','Safety'),('Head','Inventory','SemanticAgreement'),('Cached','Inventory','SemanticAgreement')]:
    case('Fault'+mode+mutation,mode=mode,restricted=False,mutation=mutation,expect='violate',invariant=inv)
case('FaultLegacyPendingPrimary',mode='Full',restricted=False,mutation='Carrier',pending=True,expect='violate')
for fault in ('CarrierLog','CarrierBody','SealLog','SealBody','Copy','Resident','Uncovered','BodyFirst','SwapToken','AdvanceOnError','TornInventory','SkipFence','Gap','CrashReuse'):
    case('Fault'+fault,fault=fault,mutation='None',expect='violate')
for fault in ('Backing','Permit','Session','Owner','Generation','Lease'):
    case('Fault'+fault,fault=fault,mutation=fault,expect='violate')
for name,inv,mut in [('Complete','NoCompletion','None'),('Retry','NoRetry','None'),('TornRetry','NoTornRetry','None'),('UniformRetry','NoUniformRetry','None'),('PendingRefusal','NoPendingRefusal','Permit'),('LostAckRetry','NoLostAckRetry','None'),('LeaseProgress','NoLeaseProgress','Lease'),('TailProgress','NoTailProgress','Tail'),('TornReject','NoTornReject','None'),('FreshRecovery','NoFreshRecovery','None'),('Quarantine','NoQuarantine','None'),('RegistryFailure','NoRegistryFailure','None'),('ZeroBudget','NoZeroPoll','None'),('HarmlessProgress','NoHarmlessProgress','None')]:
    case('Witness'+name,mutation=mut,expect='violate',invariant=inv)
case('WitnessTwoErrors',mutation='None',errors=2,expect='violate',invariant='NoTwoErrors')
def inventory_case(name,blocks=2,fault='None',expect='pass',invariant='Equivalent'):
    (root/(name+'.cfg')).write_text(f'SPECIFICATION Spec\nCHECK_DEADLOCK FALSE\nCONSTANTS Blocks = {blocks} Fault = "{fault}"\nINVARIANT {invariant}\n')
    cases.append(dict(name=name,module='PreparationInventory.tla',expect=expect,invariant=invariant))
inventory_case('SafePreparation2')
inventory_case('SafePreparation3',blocks=3)
for fault in ('WriteBetween','WrongScope','LogOnly'):
    inventory_case('FaultPreparation'+fault,fault=fault,expect='violate')
inventory_case('WitnessPreparationReuse',expect='violate',invariant='NoUsefulReuse')
inventory_case('WitnessPreparationReject',expect='violate',invariant='NoInitialReject')
(root/'checks.json').write_text(json.dumps(cases,indent=2)+'\n')
