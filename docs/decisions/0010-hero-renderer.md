# ADR 0010: Isolate the approved hero renderer

Status: accepted for the home page.

## Context

The approved design requires the original copper Milky Way component and its exact visual behaviour. The supplied, pinned renderer bundles React, React Three Fiber, Three.js and postprocessing. Replacing its rendering engine would risk changing the particle field, shaders, camera or motion.

QED normally uses server-rendered HTML with no client framework. The background is an explicit exception to that technology rule. The registry interface continues to follow it.

## Decision

Render the title, navigation, native search, exact database count and footer with Askama. Use one stylesheet. Preload the pinned renderer as a separate, self-hosted JavaScript module with low fetch priority. Start its import in the landing controller. Preload one viewport-specific WebP still of the same renderer, at high fetch priority, to display during startup or when the live renderer is unavailable. Mount it only in an aria-hidden decorative container. It owns no application state, route, input or registry data.

Keep the strict Content Security Policy. Do not add external origins, inline executable scripts, eval permissions or frames. Use the existing hashed immutable asset names and HTTP compression. Retain the source hash and licence notices with the vendored code.

Preserve the component's visual code and original framing at widths of 640 px and above. Adapt its mount point and lifecycle. On narrower screens, translate the outer galaxy group horizontally to keep the field in view. The pause gate preserves elapsed simulation time and clears pending frames. Browser Back restores the held renderer. Reduced motion renders a still frame. Search, hidden pages and offscreen scenes stop ongoing work. A visible text action pauses all hero animation.

## Consequences

The optional decorative module is larger than QED's ordinary interaction scripts. Measure it separately from the HTML, stylesheet and small controller, and keep a test for each budget. No renderer failure may affect native search, links or the count. Other pages do not load it.

A future replacement must demonstrate the same approved visual result and improve the measured cost. It cannot silently substitute a different galaxy or particle field.
