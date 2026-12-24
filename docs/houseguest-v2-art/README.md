# Houseguest v2 ("Isako's Workshop") Sticker Art Assets

Bold-outline flat chibi ("sticker") sprite set authored with `easel` for the Phase 3
single-canvas Living Space compositor (`dessplay/src/ui/factory_view/living_gfx.rs`).

## Style & Contrast Rules

Derived from the approved style study in `docs/houseguest-style/README.md`:

- **Bold dark-plum outline:** `#3d3546`, `2.0 px` primary (`1.8 px` on `32×32` Mojos), `1.1 px` interior detail lines.
- **Flat cel shading:** Solid fills with at most one hard-edged shade tone per material, no gradients or noisy texture.
- **Dark-terminal contrast (`#1e2127` backdrop):** All outer silhouette fills are lifted (`OKLCH L >= 0.43`) so nothing vanishes against `#1e2127`:
  - Isako's dark hair: `#625a82` base (`#4b4368` shade, `#867eab` crown shine)
  - Isako's AR glasses: `#ff4455` bright crimson frames with translucent `#78eeff` cyan AR lens sheen
  - Isako's workshop/school jacket: `#54799e` slate-cobalt (`#3e5d7d` shade), `#f6f3ec` shirt, `#ff4455` tie, `#5a6280` pleated skirt
  - Mojo cyber-pets: `#a6b850` olive-gold (`#7d8f36` shade, `#ece8c8` cream belly, `#5ef2ff` cyan antenna orb)
- **Strict pose-box & head-scale invariance:** All 6 Isako sprites share the exact `64×80 px` canvas box and identical `30 px` crown-to-chin head geometry (`parts/isako_head_front.easel` and `parts/isako_head_walk.easel`) so she never shrinks or pops between stand, walk, desk, sofa, and visor poses.

## Rebuilding

```bash
python3 docs/houseguest-v2-art/build.py
```

This replays all 31 `.easel` scripts through `/etc/profiles/per-user/svein/bin/easel`,
exports transparent PNGs into `dessplay/src/ui/factory_view/sprites/`, verifies exact
pixel dimensions, prints total byte size, and renders a `@2x` dark-background contact
sheet to `/tmp/isako-sheet.png`.

## Sprite Manifest (31 PNGs)

- **Isako (`64×80 px` each):** `isako_stand.png`, `isako_walk1.png`, `isako_walk2.png`, `isako_desk.png`, `isako_sofa.png`, `isako_visor.png`
- **Mojo (`32×32 px` each):** `mojo_bounce.png`, `mojo_treat.png`, `mojo_sleep.png`
- **Workbench:** `alcove_workbench.png` (`64×48`)
- **Desk ladder:** `crate_planning_table.png` (`64×48`), `iron_drafting_desk.png` (`64×48`), `triple_crt_rack.png` (`80×48`)
- **Bed ladder:** `bedroll_pallet.png` (`80×48`), `camp_cot.png` (`80×48`), `sage_sofa_futon.png` (`80×48`)
- **Light ladder:** `coal_oil_lamp.png` (`48×48`), `amber_work_lamp.png` (`48×48`), `electric_strip_light.png` (`64×32`)
- **Pantry ladder:** `corner_provision_stack.png` (`48×48`), `brass_kettle_bar.png` (`64×48`), `mini_fridge.png` (`48×56`)
- **Wall/Vanity ladder:** `chalk_wallboard.png` (`64×48`), `pointless_bookshelf.png` (`64×56`), `relay_globe.png` (`48×56`)
- **Media ladder:** `handheld_monitor.png` (`48×48`), `retro_crt_tv_a.png` (`64×56`), `retro_crt_tv_b.png` (`64×56`)
- **Pet ladder:** `folded_rag.png` (`48×32`), `mojo_basket.png` (`48×36`), `mojo_cushion.png` (`48×36`)
