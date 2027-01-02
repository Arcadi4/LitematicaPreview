use litematica_preview_core::DecodedSchematic;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Details {
    pub name: Option<String>,
    pub author: Option<String>,
    pub description: Option<String>,
    pub created_ms: Option<i64>,
    pub modified_ms: Option<i64>,
    pub data_version: Option<i32>,
    pub format_version: Option<i32>,
    pub format: String,
    pub dimensions: Option<[i32; 3]>,
    pub occupied: [i32; 3],
    pub origin: [i32; 3],
    pub file_bytes: u64,
    pub region_count: Option<u64>,
    pub entity_count: u64,
    pub blocks: u64,
    pub block_types: Option<usize>,
    pub block_entities: u64,
    pub triangles: u64,
    pub textures: u32,
    pub geometry_bytes: u64,
}

impl Details {
    /// `counts` are the material counts, so that both panels report the same totals.
    pub fn new(source: &DecodedSchematic, file_bytes: usize, counts: &[(String, u64)]) -> Self {
        let meta = source.metadata();
        Self {
            name: meta.name.clone(),
            author: meta.author.clone(),
            description: meta.description.clone(),
            created_ms: meta.created_ms,
            modified_ms: meta.modified_ms,
            data_version: meta.data_version,
            format_version: meta.format_version,
            format: meta.format.into(),
            dimensions: meta.dimensions,
            occupied: source.content_dimensions().into(),
            origin: source.content_origin().into(),
            file_bytes: file_bytes as u64,
            region_count: meta.region_count,
            entity_count: meta.entity_count,
            blocks: counts.iter().map(|(_, count)| count).sum(),
            block_types: Some(counts.len()),
            block_entities: source.block_entity_count() as u64,
            ..Self::default()
        }
    }

    pub fn dimensions(&self) -> [i32; 3] {
        self.dimensions.unwrap_or(self.occupied)
    }

    // Java releases only (misode/mcmeta versions and PrismarineJS protocolVersions).
    pub fn minecraft_version(&self) -> Option<&'static str> {
        Some(match self.data_version? {
            169 => "1.9",
            175 => "1.9.1",
            176 => "1.9.2",
            183 => "1.9.3",
            184 => "1.9.4",
            510 => "1.10",
            511 => "1.10.1",
            512 => "1.10.2",
            819 => "1.11",
            921 => "1.11.1",
            922 => "1.11.2",
            1139 => "1.12",
            1241 => "1.12.1",
            1343 => "1.12.2",
            1519 => "1.13",
            1628 => "1.13.1",
            1631 => "1.13.2",
            1952 => "1.14",
            1957 => "1.14.1",
            1963 => "1.14.2",
            1968 => "1.14.3",
            1976 => "1.14.4",
            2225 => "1.15",
            2227 => "1.15.1",
            2230 => "1.15.2",
            2566 => "1.16",
            2567 => "1.16.1",
            2578 => "1.16.2",
            2580 => "1.16.3",
            2584 => "1.16.4",
            2586 => "1.16.5",
            2724 => "1.17",
            2730 => "1.17.1",
            2860 => "1.18",
            2865 => "1.18.1",
            2975 => "1.18.2",
            3105 => "1.19",
            3117 => "1.19.1",
            3120 => "1.19.2",
            3218 => "1.19.3",
            3337 => "1.19.4",
            3463 => "1.20",
            3465 => "1.20.1",
            3578 => "1.20.2",
            3698 => "1.20.3",
            3700 => "1.20.4",
            3837 => "1.20.5",
            3839 => "1.20.6",
            3953 => "1.21",
            3955 => "1.21.1",
            4080 => "1.21.2",
            4082 => "1.21.3",
            4189 => "1.21.4",
            4325 => "1.21.5",
            4435 => "1.21.6",
            4438 => "1.21.7",
            4440 => "1.21.8",
            4554 => "1.21.9",
            4556 => "1.21.10",
            4671 => "1.21.11",
            4786 => "26.1",
            4788 => "26.1.1",
            4790 => "26.1.2",
            4903 => "26.2",
            5023 => "26.3",
            5136 => "26.4",
            5141 => "26.4.1",
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn occupied_size_is_only_a_fallback_for_missing_dimensions() {
        let mut details = Details {
            occupied: [2, 1, 3],
            ..Details::default()
        };
        assert_eq!(details.dimensions(), [2, 1, 3]);
        details.dimensions = Some([16, 4, 16]);
        assert_eq!(details.dimensions(), [16, 4, 16]);
    }
}
