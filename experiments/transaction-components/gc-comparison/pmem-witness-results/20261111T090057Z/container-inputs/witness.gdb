python

import gdb, hashlib, json, os, pathlib, re, struct, traceback
out = pathlib.Path('/witness-run/execution.json')
receipt = {'executed_sites': [], 'unexpected_stop': None}
try:
    config = json.loads(pathlib.Path('/witness-input/gdb-input.json').read_text())
    binary = pathlib.Path(config['binary'])
    receipt['binary_sha256'] = hashlib.sha256(binary.read_bytes()).hexdigest()
    assert receipt['binary_sha256'] == config['binary_sha256']
    receipt['pid_namespace'] = os.readlink('/proc/self/ns/pid')
    receipt['debugger_pid'] = os.getpid()
    receipt['debugger_status'] = pathlib.Path('/proc/self/status').read_text()
    receipt['numa_status'] = {k: re.search(r'^'+k+r':\s*(.*)$', receipt['debugger_status'], re.M).group(1)
                            for k in ('Cpus_allowed_list', 'Mems_allowed_list', 'CapEff', 'NoNewPrivs')}
    assert receipt['numa_status']['Cpus_allowed_list'] == '0-7'
    assert receipt['numa_status']['Mems_allowed_list'] == '0'
    gdb.execute('set pagination off')
    gdb.execute('set confirm off')
    gdb.execute('set disable-randomization off')
    gdb.execute('set debuginfod enabled off')
    gdb.execute('set print thread-events off')
    gdb.execute('starti')
    gdb.execute('set scheduler-locking step')
    inferior = gdb.selected_inferior()
    receipt['inferior_pid'] = inferior.pid
    receipt['inferior_status'] = pathlib.Path('/proc/%d/status' % inferior.pid).read_text()
    maps = pathlib.Path('/proc/%d/maps' % inferior.pid).read_text()
    receipt['initial_inferior_maps'] = maps
    elf = binary.read_bytes()[:64]
    assert elf[:4] == b'\x7fELF' and elf[4:6] == b'\x02\x01'
    elf_type = struct.unpack_from('<H', elf, 16)[0]
    if elf_type == 3:
        mappings = [line.split() for line in maps.splitlines()
                    if len(line.split()) >= 6 and line.split()[-1] == str(binary)
                    and int(line.split()[2], 16) == 0]
        assert len(mappings) == 1, mappings
        bias = int(mappings[0][0].split('-')[0], 16)
    else:
        assert elf_type == 2, elf_type
        bias = 0
    receipt['elf_type'] = elf_type
    receipt['load_bias'] = hex(bias)
    points = {}
    for site in config['sites']:
        match = re.match(r'([0-9a-fA-F]+):\s+(clwb|sfence)\b', site['instruction'])
        if not match:
            continue
        address = bias + int(match[1], 16)
        assert address not in points
        bp = gdb.Breakpoint('*0x%x' % address, internal=True)
        points[address] = (bp, site, match[2])
    assert points
    while inferior.pid:
        gdb.execute('continue')
        if not inferior.pid:
            break
        pc = int(gdb.parse_and_eval('$pc'))
        assert pc in points, 'unexpected stop at 0x%x' % pc
        bp, site, expected = points[pc]
        thread = gdb.selected_thread().global_num
        bp.enabled = False
        instruction = gdb.selected_frame().architecture().disassemble(pc, count=1)[0]
        assert re.match(r'^'+expected+r'\b', instruction['asm']), instruction
        length = instruction['length']
        before = bytes(inferior.read_memory(pc, length)).hex()
        gdb.execute('stepi')
        after = int(gdb.parse_and_eval('$pc'))
        assert gdb.selected_thread().global_num == thread
        assert after == pc + length, (hex(pc), hex(after), length)
        hit = dict(site, runtime_address=hex(pc), pc_after=hex(after),
                   opcode=expected, instruction_bytes=before,
                   decoded_instruction=instruction['asm'], thread=thread,
                   executions_witnessed=1, single_step_completed=True)
        receipt['executed_sites'].append(hit)
        print('PMEM_ACTUAL_INSTRUCTION_EXECUTED '+json.dumps(hit), flush=True)
    receipt['inferior_exit_code'] = int(gdb.parse_and_eval('$_exitcode'))
    counts = {op: sum(s['executions_witnessed'] for s in receipt['executed_sites'] if s['opcode'] == op)
              for op in ('clwb', 'sfence')}
    receipt['site_execution_lower_bounds'] = counts
    assert receipt['inferior_exit_code'] == 0, receipt['inferior_exit_code']
    assert counts['clwb'] > 0 and counts['sfence'] > 0, counts
    assert any(s['opcode'] == 'clwb' and 'DaxPmemMapping' in s['symbol'] for s in receipt['executed_sites'])
    receipt['successful'] = True
    out.write_text(json.dumps(receipt, indent=2)+'\n')
    print('PMEM_INFERIOR_EXIT=0', flush=True)
    print('PMEM_ACTUAL_SITE_EXECUTION clwb=%d sfence=%d' % (counts['clwb'], counts['sfence']), flush=True)
except BaseException as error:
    receipt['successful'] = False
    receipt['error'] = repr(error)
    receipt['traceback'] = traceback.format_exc()
    out.write_text(json.dumps(receipt, indent=2)+'\n')
    print(receipt['traceback'], flush=True)
    gdb.execute('quit 1')

end
