#!/usr/bin/env python3
"""Build the pinned Milky Way renderer with the QED mount and responsive framing."""
import argparse
import hashlib
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parent.parent
SOURCE_SHA256 = '6d9bc719bbd780df422ba6e93d796c68714feda442e251df14a459d507bb1058'


def render():
    original = (ROOT / 'web/vendor/milky-way-preview.original.html').read_bytes()
    if hashlib.sha256(original).hexdigest() != SOURCE_SHA256:
        raise ValueError('Pinned Milky Way source hash changed')
    module = re.search(r'<script type="module" crossorigin>(.*?)</script>', original.decode(), re.S).group(1)
    changes = {
        'FO.createRoot(document.getElementById("root")).render(At.jsx(Dm.StrictMode,{children:At.jsx(l7,{})}));':
            (ROOT / 'web/vendor/milky-way-bridge.js').read_text(),
        'setFrameloop:u((T="always")=>{const D=p().clock;D.stop(),D.elapsedTime=0,T!=="never"&&(D.start(),D.elapsedTime=0),h(()=>({frameloop:T}))},"setFrameloop")':
            'setFrameloop:u((T="always")=>{const D=p().clock;D.oldTime=performance.now();D.running=true;p().internal.frames=0;h(()=>({frameloop:T}))},"setFrameloop")',
        'onCreated:u(({gl:P})=>{P.setClearColor(p.backgroundColor,1)},"onCreated")':
            'onCreated:u((qedState)=>{qedState.gl.setClearColor(p.backgroundColor,1);qedCaptureMilkyState(qedState)},"onCreated")',
        'onReady:u(()=>T(!0),"onReady")':
            'onReady:u(()=>{T(!0);parent.postMessage({type:"qed-milky-ready"},"*")},"onReady")',
        'document.readyState==="complete"?P():window.addEventListener("load",P,{once:!0})':
            'P()',
        'A({dpr:Math.max(1,Math.min(2,window.devicePixelRatio||1))})':
            'A({dpr:Math.max(1,Math.min(2,window.devicePixelRatio||1)),width:window.innerWidth})',
        'position:[-1.2,.5,0]':
            'position:qedGalaxyPosition(E.width)',
    }
    for before, after in changes.items():
        if module.count(before) != 1:
            raise ValueError('Pinned renderer adapter no longer matches its source')
        module = module.replace(before, after)
    return '// Milky Way by Hyperiux Vault. See milky-way-LICENSE.txt.\n' + module + '\n'


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--check', action='store_true')
    args = parser.parse_args()
    target = ROOT / 'web/static/milky-way.js'
    generated = render()
    if args.check:
        if not target.exists() or target.read_text() != generated:
            raise SystemExit('Regenerate the renderer with python3 scripts/build-hero.py')
    else:
        target.write_text(generated)
    print('Pinned Milky Way renderer:', len(generated.encode()), 'bytes')
