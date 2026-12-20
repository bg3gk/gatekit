//! Global actors and templates are different namespaces. Only globals may
//! be passed to an existence query in the dialogue experiment.
pub const VOLO: &str = "2af25a85-5b9a-4794-85d3-0bd4c4d262fa";
pub const LAEZEL: &str = "58a69333-40bf-8358-1d17-fff240d7fb12";
pub const GLOBALS: [(&str, &str, &str); 2] = [
    ("S_GLO_Volo", VOLO, "3278f064-5353-4c08-ab96-c2f432d0fda0"),
    (
        "S_Player_Laezel",
        LAEZEL,
        "3a0351bd-0b2f-4fbf-84a6-30ad80bb3100",
    ),
];
