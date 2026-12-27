# Demos

- `demos/中世纪小屋 by Linvin_.litematic` is a medieval cottage by [@Linvin-1233](https://github.com/Linvin-1233).
- `demos/IrisSundae230710.litematic` is by [Lazy Alien Server](https://github.com/LazyAlienServer)
  ([lzalien.org](https://lzalien.org/)).
- `demos/CMIS 5.0 by Civic Dude.litematic` is an all-item storage system by
  [Civic Dude](https://www.youtube.com/watch?v=bvo-P9Nj71Y). The file is an
  unmodified copy of `CMIS-V5.0.litematic` from the
  [OpenST archive](https://github.com/OpenST-mc/archive/tree/320382e08ee11fdee3d88142a30bd41a3674037d/其他杂物/仓库成品/全物品仓库/CMIS-V5).
  OpenST gives special thanks to TisUnfortunate and Andrews54757.
  The [Storage Catalog component credits](https://storagecatalog.org/archives/MIS011-CMIS-5-0-Advanced-MIS-Main-Storage/#sourced-components)
  also acknowledge JayRoi, Inspector Talon, Luxar, AcaciaMeow (金合欢喵~),
  Christone, PyraLeft and kahyxen.
- `demos/YAMS 2.3 MB.litematic` is the Mini Bulk edition of
  [YAMS 2.3](https://storagecatalog.org/archives/LS006-Yams-v2-3/) by skyzy,
  Passionate Storage Techer 69 and TPS Nighthunter. Etikle created the schematic.
  The file is an unmodified copy of `YAMS V2.3 MB 1.20[仓库成品].litematic` from the
  [OpenST archive](https://github.com/OpenST-mc/archive/tree/320382e08ee11fdee3d88142a30bd41a3674037d/其他杂物/仓库成品/全物品仓库/YAMS%20V2.3%20MB%201.20).
- `demos/Woodlands.zip` contains six adjacent Java Edition Anvil regions generated
  with [minecraft-worldgen](https://github.com/zardoy/minecraft-worldgen) 0.1.7,
  Minecraft 26.3 data and seed `88`. The sample covers chunks X 0–95 and Z −32–31
  from Y 48 upward. Export through the highest non-air block in each chunk:
  the terrain heightmap predates trees and other surface features.
  The Transitions previews use the centre of `r.1.0.mca`.
- `demos/Nether.zip` and `demos/End.zip` are original procedural landscapes
  generated for this preview with a custom Node.js script. They use seed `88`
  for the noise and feature placement, not Minecraft's terrain generator.
  Each archive contains one Java Edition Anvil region, `r.0.0.mca`
  (`DataVersion` 5023). It spans chunks X and Z 0–31, with the first view
  centred at block X 256, Z 256.
  - The Nether (Y 0–127) has a vaulted netherrack ceiling capped with bedrock.
    Set the top visible layer to Y 102 to see the fortress bridge, lava basin
    and giant fungi below it.
  - The End (Y 9–113) has a central island with an exit portal and ten
    obsidian pillars. Smaller islands across the void carry chorus plants
    and End cities.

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
