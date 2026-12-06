#!/usr/bin/env python3
"""Build the pinned Milky Way renderer with the QED mount, responsive framing and still handoff."""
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
    # Each change names how often its source text occurs. A mismatch means the pinned
    # source moved and the adapter must be reviewed, never applied partially.
    changes = [
        ('FO.createRoot(document.getElementById("root")).render(At.jsx(Dm.StrictMode,{children:At.jsx(l7,{})}));',
         (ROOT / 'web/vendor/milky-way-bridge.js').read_text(), 1),
        ('setFrameloop:u((T="always")=>{const D=p().clock;D.stop(),D.elapsedTime=0,T!=="never"&&(D.start(),D.elapsedTime=0),h(()=>({frameloop:T}))},"setFrameloop")',
         'setFrameloop:u((T="always")=>{const D=p().clock;D.oldTime=performance.now();D.running=true;p().internal.frames=0;h(()=>({frameloop:T}))},"setFrameloop")', 1),
        ('onCreated:u(({gl:P})=>{P.setClearColor(p.backgroundColor,1)},"onCreated")',
         'onCreated:u((qedState)=>{qedState.gl.setClearColor(p.backgroundColor,1);qedCaptureMilkyState(qedState)},"onCreated")', 1),
        # The component's own warm-up ends here. The bridge decides when the canvas is shown.
        ('onReady:u(()=>T(!0),"onReady")',
         'onReady:u(()=>{T(!0);qedMilkySceneReady();parent.postMessage({type:"qed-milky-ready"},"*")},"onReady")', 1),
        ('document.readyState==="complete"?P():window.addEventListener("load",P,{once:!0})',
         'P()', 1),
        # Draw at the density of the displayed still. Sprite sizes are capped in device pixels,
        # so a fractional display density would otherwise differ from every capture.
        ('A({dpr:Math.max(1,Math.min(2,window.devicePixelRatio||1))})',
         'A({dpr:qedRenderDensity(),width:window.innerWidth})', 1),
        ('uPixelRatio:{value:Math.min(typeof window<"u"?window.devicePixelRatio:1,2)}',
         'uPixelRatio:{value:qedRenderDensity()}', 2),
        ('position:[-1.2,.5,0]',
         'position:qedGalaxyPosition(E.width)', 1),
        # Screen-space effects read the framing of the still while the canvas replaces it.
        # qedFrame is (1, 1, 1, 1) outside the handoff, which is the original shader.
        ('const k2=`\nuniform float uBlurStrength;',
         'const k2=`\nuniform vec4 qedFrame;\nuniform float uBlurStrength;', 1),
        (',jI=`\nuniform float uBlurStrength;',
         ',jI=`\nuniform vec4 qedFrame;\nuniform float uBlurStrength;', 1),
        ('  vec2 center = uv - 0.5;',
         '  vec2 center = (uv - 0.5) * qedFrame.xy;', 2),
        ('    vec2 offset = offsets[i] * radius * texelSize;',
         '    vec2 offset = offsets[i] * radius * texelSize * qedFrame.zw;', 2),
        ('["uResolution",new yi(new De(n[0],n[1]))]]);super("EdgeBlurEffect",i,{uniforms:r})}',
         '["uResolution",new yi(new De(n[0],n[1]))],["qedFrame",new yi({x:1,y:1,z:1,w:1})]]);super("EdgeBlurEffect",i,{uniforms:r});qedFrameEffects.add(this)}', 1),
        ('e2=`uniform float offset;uniform float darkness;',
         'e2=`uniform vec4 qedFrame;uniform float offset;uniform float darkness;', 1),
        ('float d=distance(uv,center);',
         'float d=length((uv-center)*qedFrame.xy);', 1),
        ('uniforms:new Map([["offset",new yi(i)],["darkness",new yi(r)]])})}',
         'uniforms:new Map([["offset",new yi(i)],["darkness",new yi(r)],["qedFrame",new yi({x:1,y:1,z:1,w:1})]])});qedFrameEffects.add(this)}', 1),
    ]
    for before, after, count in changes:
        if module.count(before) != count:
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
