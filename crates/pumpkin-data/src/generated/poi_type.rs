/* This file is generated. Do not edit manually. */
use crate::tag::{RegistryKey, Taggable};
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PoiType {
    Armorer = 0u8,
    Butcher = 1u8,
    Cartographer = 2u8,
    Cleric = 3u8,
    Farmer = 4u8,
    Fisherman = 5u8,
    Fletcher = 6u8,
    Leatherworker = 7u8,
    Librarian = 8u8,
    Mason = 9u8,
    Shepherd = 10u8,
    Toolsmith = 11u8,
    Weaponsmith = 12u8,
    Home = 13u8,
    Meeting = 14u8,
    Beehive = 15u8,
    BeeNest = 16u8,
    NetherPortal = 17u8,
    Lodestone = 18u8,
    LightningRod = 19u8,
}
static POI_TYPE_BY_STATE: phf::Map<u16, PoiType> = phf::phf_map! { 18428u16 => PoiType :: Armorer , 18429u16 => PoiType :: Armorer , 18430u16 => PoiType :: Armorer , 18431u16 => PoiType :: Armorer , 18432u16 => PoiType :: Armorer , 18433u16 => PoiType :: Armorer , 18434u16 => PoiType :: Armorer , 18435u16 => PoiType :: Armorer , 18420u16 => PoiType :: Butcher , 18421u16 => PoiType :: Butcher , 18422u16 => PoiType :: Butcher , 18423u16 => PoiType :: Butcher , 18424u16 => PoiType :: Butcher , 18425u16 => PoiType :: Butcher , 18426u16 => PoiType :: Butcher , 18427u16 => PoiType :: Butcher , 18436u16 => PoiType :: Cartographer , 7390u16 => PoiType :: Cleric , 7391u16 => PoiType :: Cleric , 7392u16 => PoiType :: Cleric , 7393u16 => PoiType :: Cleric , 7394u16 => PoiType :: Cleric , 7395u16 => PoiType :: Cleric , 7396u16 => PoiType :: Cleric , 7397u16 => PoiType :: Cleric , 19372u16 => PoiType :: Farmer , 19373u16 => PoiType :: Farmer , 19374u16 => PoiType :: Farmer , 19375u16 => PoiType :: Farmer , 19376u16 => PoiType :: Farmer , 19377u16 => PoiType :: Farmer , 19378u16 => PoiType :: Farmer , 19379u16 => PoiType :: Farmer , 19380u16 => PoiType :: Farmer , 18408u16 => PoiType :: Fisherman , 18409u16 => PoiType :: Fisherman , 18410u16 => PoiType :: Fisherman , 18411u16 => PoiType :: Fisherman , 18412u16 => PoiType :: Fisherman , 18413u16 => PoiType :: Fisherman , 18414u16 => PoiType :: Fisherman , 18415u16 => PoiType :: Fisherman , 18416u16 => PoiType :: Fisherman , 18417u16 => PoiType :: Fisherman , 18418u16 => PoiType :: Fisherman , 18419u16 => PoiType :: Fisherman , 18437u16 => PoiType :: Fletcher , 7398u16 => PoiType :: Leatherworker , 7402u16 => PoiType :: Leatherworker , 7403u16 => PoiType :: Leatherworker , 7404u16 => PoiType :: Leatherworker , 7405u16 => PoiType :: Leatherworker , 7399u16 => PoiType :: Leatherworker , 7400u16 => PoiType :: Leatherworker , 7401u16 => PoiType :: Leatherworker , 18450u16 => PoiType :: Librarian , 18451u16 => PoiType :: Librarian , 18452u16 => PoiType :: Librarian , 18453u16 => PoiType :: Librarian , 18454u16 => PoiType :: Librarian , 18455u16 => PoiType :: Librarian , 18456u16 => PoiType :: Librarian , 18457u16 => PoiType :: Librarian , 18458u16 => PoiType :: Librarian , 18459u16 => PoiType :: Librarian , 18460u16 => PoiType :: Librarian , 18461u16 => PoiType :: Librarian , 18462u16 => PoiType :: Librarian , 18463u16 => PoiType :: Librarian , 18464u16 => PoiType :: Librarian , 18465u16 => PoiType :: Librarian , 18467u16 => PoiType :: Mason , 18468u16 => PoiType :: Mason , 18469u16 => PoiType :: Mason , 18470u16 => PoiType :: Mason , 18404u16 => PoiType :: Shepherd , 18405u16 => PoiType :: Shepherd , 18406u16 => PoiType :: Shepherd , 18407u16 => PoiType :: Shepherd , 18466u16 => PoiType :: Toolsmith , 18438u16 => PoiType :: Weaponsmith , 18439u16 => PoiType :: Weaponsmith , 18440u16 => PoiType :: Weaponsmith , 18441u16 => PoiType :: Weaponsmith , 18442u16 => PoiType :: Weaponsmith , 18443u16 => PoiType :: Weaponsmith , 18444u16 => PoiType :: Weaponsmith , 18445u16 => PoiType :: Weaponsmith , 18446u16 => PoiType :: Weaponsmith , 18447u16 => PoiType :: Weaponsmith , 18448u16 => PoiType :: Weaponsmith , 18449u16 => PoiType :: Weaponsmith , 1928u16 => PoiType :: Home , 1930u16 => PoiType :: Home , 1932u16 => PoiType :: Home , 1934u16 => PoiType :: Home , 1936u16 => PoiType :: Home , 1938u16 => PoiType :: Home , 1940u16 => PoiType :: Home , 1942u16 => PoiType :: Home , 1864u16 => PoiType :: Home , 1866u16 => PoiType :: Home , 1868u16 => PoiType :: Home , 1870u16 => PoiType :: Home , 1872u16 => PoiType :: Home , 1874u16 => PoiType :: Home , 1876u16 => PoiType :: Home , 1878u16 => PoiType :: Home , 1880u16 => PoiType :: Home , 1882u16 => PoiType :: Home , 1884u16 => PoiType :: Home , 1886u16 => PoiType :: Home , 1888u16 => PoiType :: Home , 1890u16 => PoiType :: Home , 1892u16 => PoiType :: Home , 1894u16 => PoiType :: Home , 1832u16 => PoiType :: Home , 1834u16 => PoiType :: Home , 1836u16 => PoiType :: Home , 1838u16 => PoiType :: Home , 1840u16 => PoiType :: Home , 1842u16 => PoiType :: Home , 1844u16 => PoiType :: Home , 1846u16 => PoiType :: Home , 1800u16 => PoiType :: Home , 1802u16 => PoiType :: Home , 1804u16 => PoiType :: Home , 1806u16 => PoiType :: Home , 1808u16 => PoiType :: Home , 1810u16 => PoiType :: Home , 1812u16 => PoiType :: Home , 1814u16 => PoiType :: Home , 1896u16 => PoiType :: Home , 1898u16 => PoiType :: Home , 1900u16 => PoiType :: Home , 1902u16 => PoiType :: Home , 1904u16 => PoiType :: Home , 1906u16 => PoiType :: Home , 1908u16 => PoiType :: Home , 1910u16 => PoiType :: Home , 1736u16 => PoiType :: Home , 1738u16 => PoiType :: Home , 1740u16 => PoiType :: Home , 1742u16 => PoiType :: Home , 1744u16 => PoiType :: Home , 1746u16 => PoiType :: Home , 1748u16 => PoiType :: Home , 1750u16 => PoiType :: Home , 1816u16 => PoiType :: Home , 1818u16 => PoiType :: Home , 1820u16 => PoiType :: Home , 1822u16 => PoiType :: Home , 1824u16 => PoiType :: Home , 1826u16 => PoiType :: Home , 1828u16 => PoiType :: Home , 1830u16 => PoiType :: Home , 1768u16 => PoiType :: Home , 1770u16 => PoiType :: Home , 1772u16 => PoiType :: Home , 1774u16 => PoiType :: Home , 1776u16 => PoiType :: Home , 1778u16 => PoiType :: Home , 1780u16 => PoiType :: Home , 1782u16 => PoiType :: Home , 1720u16 => PoiType :: Home , 1722u16 => PoiType :: Home , 1724u16 => PoiType :: Home , 1726u16 => PoiType :: Home , 1728u16 => PoiType :: Home , 1730u16 => PoiType :: Home , 1732u16 => PoiType :: Home , 1734u16 => PoiType :: Home , 1704u16 => PoiType :: Home , 1706u16 => PoiType :: Home , 1708u16 => PoiType :: Home , 1710u16 => PoiType :: Home , 1712u16 => PoiType :: Home , 1714u16 => PoiType :: Home , 1716u16 => PoiType :: Home , 1718u16 => PoiType :: Home , 1784u16 => PoiType :: Home , 1786u16 => PoiType :: Home , 1788u16 => PoiType :: Home , 1790u16 => PoiType :: Home , 1792u16 => PoiType :: Home , 1794u16 => PoiType :: Home , 1796u16 => PoiType :: Home , 1798u16 => PoiType :: Home , 1848u16 => PoiType :: Home , 1850u16 => PoiType :: Home , 1852u16 => PoiType :: Home , 1854u16 => PoiType :: Home , 1856u16 => PoiType :: Home , 1858u16 => PoiType :: Home , 1860u16 => PoiType :: Home , 1862u16 => PoiType :: Home , 1912u16 => PoiType :: Home , 1914u16 => PoiType :: Home , 1916u16 => PoiType :: Home , 1918u16 => PoiType :: Home , 1920u16 => PoiType :: Home , 1922u16 => PoiType :: Home , 1924u16 => PoiType :: Home , 1926u16 => PoiType :: Home , 1688u16 => PoiType :: Home , 1690u16 => PoiType :: Home , 1692u16 => PoiType :: Home , 1694u16 => PoiType :: Home , 1696u16 => PoiType :: Home , 1698u16 => PoiType :: Home , 1700u16 => PoiType :: Home , 1702u16 => PoiType :: Home , 1752u16 => PoiType :: Home , 1754u16 => PoiType :: Home , 1756u16 => PoiType :: Home , 1758u16 => PoiType :: Home , 1760u16 => PoiType :: Home , 1762u16 => PoiType :: Home , 1764u16 => PoiType :: Home , 1766u16 => PoiType :: Home , 18471u16 => PoiType :: Meeting , 18472u16 => PoiType :: Meeting , 18473u16 => PoiType :: Meeting , 18474u16 => PoiType :: Meeting , 18475u16 => PoiType :: Meeting , 18476u16 => PoiType :: Meeting , 18477u16 => PoiType :: Meeting , 18478u16 => PoiType :: Meeting , 18479u16 => PoiType :: Meeting , 18480u16 => PoiType :: Meeting , 18481u16 => PoiType :: Meeting , 18482u16 => PoiType :: Meeting , 18483u16 => PoiType :: Meeting , 18484u16 => PoiType :: Meeting , 18485u16 => PoiType :: Meeting , 18486u16 => PoiType :: Meeting , 18487u16 => PoiType :: Meeting , 18488u16 => PoiType :: Meeting , 18489u16 => PoiType :: Meeting , 18490u16 => PoiType :: Meeting , 18491u16 => PoiType :: Meeting , 18492u16 => PoiType :: Meeting , 18493u16 => PoiType :: Meeting , 18494u16 => PoiType :: Meeting , 18495u16 => PoiType :: Meeting , 18496u16 => PoiType :: Meeting , 18497u16 => PoiType :: Meeting , 18498u16 => PoiType :: Meeting , 18499u16 => PoiType :: Meeting , 18500u16 => PoiType :: Meeting , 18501u16 => PoiType :: Meeting , 18502u16 => PoiType :: Meeting , 19421u16 => PoiType :: Beehive , 19422u16 => PoiType :: Beehive , 19423u16 => PoiType :: Beehive , 19424u16 => PoiType :: Beehive , 19425u16 => PoiType :: Beehive , 19426u16 => PoiType :: Beehive , 19427u16 => PoiType :: Beehive , 19428u16 => PoiType :: Beehive , 19429u16 => PoiType :: Beehive , 19430u16 => PoiType :: Beehive , 19431u16 => PoiType :: Beehive , 19432u16 => PoiType :: Beehive , 19433u16 => PoiType :: Beehive , 19434u16 => PoiType :: Beehive , 19435u16 => PoiType :: Beehive , 19436u16 => PoiType :: Beehive , 19437u16 => PoiType :: Beehive , 19438u16 => PoiType :: Beehive , 19439u16 => PoiType :: Beehive , 19440u16 => PoiType :: Beehive , 19441u16 => PoiType :: Beehive , 19442u16 => PoiType :: Beehive , 19443u16 => PoiType :: Beehive , 19444u16 => PoiType :: Beehive , 19397u16 => PoiType :: BeeNest , 19398u16 => PoiType :: BeeNest , 19399u16 => PoiType :: BeeNest , 19400u16 => PoiType :: BeeNest , 19401u16 => PoiType :: BeeNest , 19402u16 => PoiType :: BeeNest , 19403u16 => PoiType :: BeeNest , 19404u16 => PoiType :: BeeNest , 19405u16 => PoiType :: BeeNest , 19406u16 => PoiType :: BeeNest , 19407u16 => PoiType :: BeeNest , 19408u16 => PoiType :: BeeNest , 19409u16 => PoiType :: BeeNest , 19410u16 => PoiType :: BeeNest , 19411u16 => PoiType :: BeeNest , 19412u16 => PoiType :: BeeNest , 19413u16 => PoiType :: BeeNest , 19414u16 => PoiType :: BeeNest , 19415u16 => PoiType :: BeeNest , 19416u16 => PoiType :: BeeNest , 19417u16 => PoiType :: BeeNest , 19418u16 => PoiType :: BeeNest , 19419u16 => PoiType :: BeeNest , 19420u16 => PoiType :: BeeNest , 5864u16 => PoiType :: NetherPortal , 5865u16 => PoiType :: NetherPortal , 19459u16 => PoiType :: Lodestone , 24724u16 => PoiType :: LightningRod , 24725u16 => PoiType :: LightningRod , 24726u16 => PoiType :: LightningRod , 24727u16 => PoiType :: LightningRod , 24728u16 => PoiType :: LightningRod , 24729u16 => PoiType :: LightningRod , 24730u16 => PoiType :: LightningRod , 24731u16 => PoiType :: LightningRod , 24732u16 => PoiType :: LightningRod , 24733u16 => PoiType :: LightningRod , 24734u16 => PoiType :: LightningRod , 24735u16 => PoiType :: LightningRod , 24736u16 => PoiType :: LightningRod , 24737u16 => PoiType :: LightningRod , 24738u16 => PoiType :: LightningRod , 24739u16 => PoiType :: LightningRod , 24740u16 => PoiType :: LightningRod , 24741u16 => PoiType :: LightningRod , 24742u16 => PoiType :: LightningRod , 24743u16 => PoiType :: LightningRod , 24744u16 => PoiType :: LightningRod , 24745u16 => PoiType :: LightningRod , 24746u16 => PoiType :: LightningRod , 24747u16 => PoiType :: LightningRod , };
impl PoiType {
    pub const ALL: &'static [Self] = &[
        Self::Armorer,
        Self::Butcher,
        Self::Cartographer,
        Self::Cleric,
        Self::Farmer,
        Self::Fisherman,
        Self::Fletcher,
        Self::Leatherworker,
        Self::Librarian,
        Self::Mason,
        Self::Shepherd,
        Self::Toolsmith,
        Self::Weaponsmith,
        Self::Home,
        Self::Meeting,
        Self::Beehive,
        Self::BeeNest,
        Self::NetherPortal,
        Self::Lodestone,
        Self::LightningRod,
    ];
    #[must_use]
    pub const fn id(self) -> u8 {
        self as u8
    }
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Armorer => "armorer",
            Self::Butcher => "butcher",
            Self::Cartographer => "cartographer",
            Self::Cleric => "cleric",
            Self::Farmer => "farmer",
            Self::Fisherman => "fisherman",
            Self::Fletcher => "fletcher",
            Self::Leatherworker => "leatherworker",
            Self::Librarian => "librarian",
            Self::Mason => "mason",
            Self::Shepherd => "shepherd",
            Self::Toolsmith => "toolsmith",
            Self::Weaponsmith => "weaponsmith",
            Self::Home => "home",
            Self::Meeting => "meeting",
            Self::Beehive => "beehive",
            Self::BeeNest => "bee_nest",
            Self::NetherPortal => "nether_portal",
            Self::Lodestone => "lodestone",
            Self::LightningRod => "lightning_rod",
        }
    }
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "armorer" | "minecraft:armorer" => Some(Self::Armorer),
            "butcher" | "minecraft:butcher" => Some(Self::Butcher),
            "cartographer" | "minecraft:cartographer" => Some(Self::Cartographer),
            "cleric" | "minecraft:cleric" => Some(Self::Cleric),
            "farmer" | "minecraft:farmer" => Some(Self::Farmer),
            "fisherman" | "minecraft:fisherman" => Some(Self::Fisherman),
            "fletcher" | "minecraft:fletcher" => Some(Self::Fletcher),
            "leatherworker" | "minecraft:leatherworker" => Some(Self::Leatherworker),
            "librarian" | "minecraft:librarian" => Some(Self::Librarian),
            "mason" | "minecraft:mason" => Some(Self::Mason),
            "shepherd" | "minecraft:shepherd" => Some(Self::Shepherd),
            "toolsmith" | "minecraft:toolsmith" => Some(Self::Toolsmith),
            "weaponsmith" | "minecraft:weaponsmith" => Some(Self::Weaponsmith),
            "home" | "minecraft:home" => Some(Self::Home),
            "meeting" | "minecraft:meeting" => Some(Self::Meeting),
            "beehive" | "minecraft:beehive" => Some(Self::Beehive),
            "bee_nest" | "minecraft:bee_nest" => Some(Self::BeeNest),
            "nether_portal" | "minecraft:nether_portal" => Some(Self::NetherPortal),
            "lodestone" | "minecraft:lodestone" => Some(Self::Lodestone),
            "lightning_rod" | "minecraft:lightning_rod" => Some(Self::LightningRod),
            _ => None,
        }
    }
    #[must_use]
    pub const fn max_tickets(self) -> i32 {
        match self {
            Self::Armorer => 1i32,
            Self::Butcher => 1i32,
            Self::Cartographer => 1i32,
            Self::Cleric => 1i32,
            Self::Farmer => 1i32,
            Self::Fisherman => 1i32,
            Self::Fletcher => 1i32,
            Self::Leatherworker => 1i32,
            Self::Librarian => 1i32,
            Self::Mason => 1i32,
            Self::Shepherd => 1i32,
            Self::Toolsmith => 1i32,
            Self::Weaponsmith => 1i32,
            Self::Home => 1i32,
            Self::Meeting => 32i32,
            Self::Beehive => 0i32,
            Self::BeeNest => 0i32,
            Self::NetherPortal => 0i32,
            Self::Lodestone => 0i32,
            Self::LightningRod => 0i32,
        }
    }
    #[must_use]
    pub const fn valid_range(self) -> i32 {
        match self {
            Self::Armorer => 1i32,
            Self::Butcher => 1i32,
            Self::Cartographer => 1i32,
            Self::Cleric => 1i32,
            Self::Farmer => 1i32,
            Self::Fisherman => 1i32,
            Self::Fletcher => 1i32,
            Self::Leatherworker => 1i32,
            Self::Librarian => 1i32,
            Self::Mason => 1i32,
            Self::Shepherd => 1i32,
            Self::Toolsmith => 1i32,
            Self::Weaponsmith => 1i32,
            Self::Home => 1i32,
            Self::Meeting => 6i32,
            Self::Beehive => 1i32,
            Self::BeeNest => 1i32,
            Self::NetherPortal => 1i32,
            Self::Lodestone => 1i32,
            Self::LightningRod => 1i32,
        }
    }
    #[must_use]
    pub fn from_state_id(state_id: u16) -> Option<Self> {
        POI_TYPE_BY_STATE.get(&state_id).copied()
    }
}
impl Taggable for PoiType {
    #[inline]
    fn tag_key() -> RegistryKey {
        RegistryKey::PointOfInterestType
    }
    #[inline]
    fn registry_key(&self) -> &str {
        self.name()
    }
    #[inline]
    fn registry_id(&self) -> u16 {
        u16::from(self.id())
    }
}
