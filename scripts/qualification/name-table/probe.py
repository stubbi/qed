"""One fixed Mathlib control, only on the signature-checked images. No registry writes."""
import hashlib
import json
import statistics
import subprocess

SHELL = r'''
set -euo pipefail
export LEAN_SYSROOT=/opt/lean/v4.33.1
export LEAN_PATH="/input/lean:$LEAN_SYSROOT/lib/lean"
export HOME=/tmp QED_EXPORT_CHECKS="$1"
for kernel in lean-4.33.1 lean4lean-4.33.1; do
    qed-verify export-check --env /opt/qed/environments/env-v4.33.1-core.json \
      --library-id "$1" --kernel "$kernel" --request /work/request.json \
      --image-digest "sha256:$2" --name-table-sha256 "$3" --cpu-seconds 30
done
shift 3
for k in lean lean4lean; do
    cmd=(/opt/qed-export/v4.33.1/bin/qed-leanchecker-export)
    if [[ $k == lean4lean ]]; then
        cmd=(/opt/lean4lean/v4.33.1/bin/qed-lean4lean-export --config:whnf=1000000000 --config:lazyDelta=1000000000)
    fi
    for i in {1..7}; do
        start=$(date +%s%N)
        coproc CHECKER { exec "${cmd[@]}" --pool "$@"; }
        pid=$CHECKER_PID
        input=${CHECKER[1]}
        exec 7<&"${CHECKER[0]}"
        read -r -t 90 ready <&7
        [[ "$ready" == ready ]]
        begin=$(date +%s%N)
        exec 8>&"$input"
        exec {input}>&-
        cat /work/frame >&8
        exec 8>&-
        result=$(cat <&7)
        wait "$pid"
        end=$(date +%s%N)
        exec 7<&-
        grep -Eq '^checked [1-9][0-9]* declarations$' <<<"$result"
        echo "$k $i $((begin-start)) $((end-begin))"
    done
done
'''


def probe(verify, source, work, env, image, digest, docker_args):
    r, _ = json.JSONDecoder().raw_decode((work/'reading').read_text())
    lines = (work/'canonical').read_text().split('\n')[:-1]
    modules = list(dict.fromkeys(r['library_imports']))
    form = r['canonical']['form']
    req = dict(schema='qed.kernel-request/v1', environment=env,
               library=dict(image_digest='sha256:'+image, name_table_sha256=digest),
               export=dict(form=form, sha256=r['canonical']['sha256'], lines=lines),
               imports=[dict(module=m) for m in modules])
    (work/'request.json').write_text(json.dumps(req))
    headers = [dict(format='qed.kernel-input/v1', imports=[m.split('.') for m in modules], units=1),
               dict(copies=[], form=form, kind='submission', lines=len(lines))]
    frame = b''.join((json.dumps(h, sort_keys=True, separators=(',', ':'))+'\n').encode()
                     for h in headers) + (work/'canonical').read_bytes()
    (work/'frame').write_bytes(frame)
    (work/'probe.sh').write_text(SHELL)
    mount = f'/opt/env/{env}'
    args = ['docker','run','--rm','--pull=never','--network=none','--read-only',
            '--cap-drop=ALL','--security-opt=no-new-privileges','--tmpfs=/tmp',*docker_args,
            '-v',f'{source}:/input:ro','-v',f'{work}:/work:ro',
            '-v',f'{source}/library.json:{mount}/library.json:ro',
            '-v',f'{source}/lean:{mount}/lib/lean:ro',
            '-v',f'{source}/packages:{mount}/workspace/.lake/packages:ro',
            '--entrypoint=/bin/bash', verify, '/work/probe.sh',env,image,digest,*modules]
    p = subprocess.run(args, text=True, timeout=1800, stdout=subprocess.PIPE)
    print(p.stdout,flush=True)
    p.check_returncode()
    rows = p.stdout.splitlines()
    for i, name in enumerate(['lean','lean4lean']):
        cold = json.loads(rows[i])
        if (cold['verdict'] != 'accepted' or cold['exit_code'] != 0 or not cold['checked']
                or cold['kernel'] != name+'-4.33.1'
                or cold['input_sha256'] != hashlib.sha256(frame).hexdigest()):
            raise ValueError('control or input mismatch')
        times = [row.split() for row in rows[2:] if row.startswith(name+' ')]
        if [t[1] for t in times] != list(map(str,range(1,8))):
            raise ValueError('missing samples')
        print('FC_CONTROL_MS',name,'one_shot',cold['wall_ms'],'prepare_median',
              statistics.median(int(t[2]) for t in times)/1e6,'after_ready_median',
              statistics.median(int(t[3]) for t in times)/1e6)
