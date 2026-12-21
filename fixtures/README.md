# Demos

- `demos/中世纪小屋 by Linvin_.litematic` is a medieval cottage by Linvin_.
- `demos/Woodlands.zip` contains six adjacent Java Edition Anvil regions generated
  with [minecraft-worldgen](https://github.com/zardoy/minecraft-worldgen) 0.1.7,
  Minecraft 26.3 data and seed `88`. The sample covers chunks X 0–95 and Z −32–31
  from Y 48 upward. The Transitions previews use the centre of `r.1.0.mca`.

# Format fixtures

`formats/` holds one minimal file for each supported file format, used by the
native format tests. Each is small enough to be read in full, and the tests
assert what it decodes to rather than any upstream content.

- `Structure.nbt` is a gzipped Java structure. Its palette is `minecraft:oak_log` with `axis=y`, `minecraft:chest`, and `minecraft:air`; it places the log at `(0,0,0)`, the chest at `(2,0,0)` with a block entity, and one armor stand. A third entry names palette index 2, which is air, so it must be dropped on import: two blocks and one entity is the correct result.
- `Structure.snbt` is the same structure as text, spelled with the brace block-state form (`state: "minecraft:oak_log{axis=y}"`), which Nucleation's own reader rejects. It loads through the normalization retry.
- `Classic.schematic` is a gzipped MCEdit `.schematic`: seven `minecraft:stone` cells and one air cell, so it decodes to seven blocks.
- `Sponge.schem` is a gzipped Sponge schematic v2 with the same seven-cell shape and palette.
- `Bedrock.mcstructure` is an uncompressed Bedrock structure. It is produced by Nucleation's own writer rather than by hand, because its `block_indices` layers are `TAG_List` of `TAG_Int` and a hand-built `TAG_Int_Array` layer is skipped silently. It decodes to seven `minecraft:stone` blocks.
- `Snapshot.nusn` is Nucleation's snapshot of that same seven-block source.
