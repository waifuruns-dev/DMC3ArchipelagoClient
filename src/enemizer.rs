//! Enemy randomizer (enemizer).
//!
//! Every enemy a room spawns goes through the game's "spawn enemy" function (dmc3.exe+1A4680),
//! which takes a CreateEnemyActorData (enemy id at +0, variant at +0x28). We hook it, swap the
//! enemy id for a random one from a safe pool, call the game's function, then put the original id
//! back so the room's own spawn data is never changed.
//!
//! Choices are seeded: the apworld sends `enemizer_seed`, and each pick is a hash of that seed plus
//! the mission, room and original enemy (one replacement per enemy type per room), plus the spawn's
//! position from the room's spawn data in mixed mode (every spawn picked separately). None of that
//! changes between loads, so the same seed always gives the same enemies, reloads included.
//!
//! An enemy can only spawn if its model files are loaded, and normally only the mission's own
//! enemies are. `enemy_files` loads every enemy's files once (ported from Crimson) and swaps them
//! in while a randomized enemy spawns, so any pool enemy can go anywhere. Until those are ready
//! (they load in the background after connecting), only enemies whose files the game already has
//! loaded are picked.
//!
//! Enemy ids, file sets, the spawn function and the file list all come from DMC3 Crimson
//! (berthrage/DMC3-Crimson, zlib license), including its notes on which enemies break when
//! spawned this way.

use crate::create_hook;
use crate::data::game_structs::{GameData, SessionData};
use crate::enemy_files;
use crate::mapping::MAPPING;
use crate::utilities::DMC3_ADDRESS;
use minhook::{MH_STATUS, MinHook};
use std::sync::{Mutex, OnceLock};

pub const SPAWN_ENEMY_ADDR: usize = 0x1A4680;
pub static ORIGINAL_SPAWN_ENEMY: OnceLock<unsafe extern "C" fn(this: usize, data: usize) -> usize> =
    OnceLock::new();

/// `enemy_randomizer` option values (match the apworld)
const MODE_OFF: u8 = 0;
const MODE_PER_TYPE: u8 = 1;
const MODE_MIXED: u8 = 2;

/// Enemy ids (Crimson's ENEMY enum) that can be swapped in and out, with the file sets they use.
/// The Seven Hells all share em000, which the game may list under several file set numbers.
const HELL_FILE_SETS: &[u32] = &[0, 4, 10, 15, 28, 29];
struct PoolEnemy {
    id: u32,
    name: &'static str,
    file_sets: &'static [u32],
    /// This enemy's spawns can be swapped for another enemy
    replaceable: bool,
    /// This enemy can be swapped in for another enemy
    spawnable: bool,
    /// When swapped in, spawn with method 0 ("just appear", what Crimson's enemy spawner uses)
    /// instead of the replaced enemy's entrance, which this enemy may not support
    plain_spawn: bool,
    /// When swapped in, spawn with this variant instead of the replaced enemy's (variants mean
    /// different things per enemy: a Dullahan given an Enigma's variant 1 flies a scripted path)
    variant: Option<u32>,
    /// A boss: while one is swapped into a room, the boss camera is turned off
    boss: bool,
}
const fn e(id: u32, name: &'static str, file_sets: &'static [u32]) -> PoolEnemy {
    PoolEnemy { id, name, file_sets, replaceable: true, spawnable: true, plain_spawn: false, variant: None, boss: false }
}
/// Added after the first enemizer test: spawned with method 0
const fn e_plain(id: u32, name: &'static str, file_sets: &'static [u32]) -> PoolEnemy {
    PoolEnemy { id, name, file_sets, replaceable: true, spawnable: true, plain_spawn: true, variant: None, boss: false }
}
/// Bosses swap in as variant 0 unless the entry sets one (another enemy's variant can turn a boss
/// passive or stuck, e.g. Lady and Doppelganger with an Enigma's variant 1)
const fn boss(mut enemy: PoolEnemy) -> PoolEnemy {
    enemy.boss = true;
    if enemy.variant.is_none() {
        enemy.variant = Some(0);
    }
    enemy
}
const fn with_variant(mut enemy: PoolEnemy, variant: u32) -> PoolEnemy {
    enemy.variant = Some(variant);
    enemy
}
/// Can be swapped in, but its own spawns stay (the chessboard pieces)
const fn spawn_only(id: u32, name: &'static str, file_sets: &'static [u32]) -> PoolEnemy {
    PoolEnemy { id, name, file_sets, replaceable: false, spawnable: true, plain_spawn: true, variant: None, boss: false }
}
/// Only spawned through the test file (enemizer_force.txt), never by a seed
const fn test_only(id: u32, name: &'static str, file_sets: &'static [u32]) -> PoolEnemy {
    PoolEnemy { id, name, file_sets, replaceable: false, spawnable: false, plain_spawn: true, variant: None, boss: false }
}
const POOL: &[PoolEnemy] = &[
    e(0, "Hell Pride 1", HELL_FILE_SETS),
    e(1, "Hell Pride 2", HELL_FILE_SETS),
    e(2, "Hell Pride 3", HELL_FILE_SETS),
    e(3, "Hell Pride 4", HELL_FILE_SETS),
    e(4, "Hell Gluttony 1", HELL_FILE_SETS),
    e(5, "Hell Gluttony 2", HELL_FILE_SETS),
    e(6, "Hell Gluttony 3", HELL_FILE_SETS),
    e(7, "Hell Gluttony 4", HELL_FILE_SETS),
    e(8, "Hell Lust 1", HELL_FILE_SETS),
    e(9, "Hell Lust 2", HELL_FILE_SETS),
    e(10, "Hell Lust 3", HELL_FILE_SETS),
    e(11, "Hell Lust 4", HELL_FILE_SETS),
    e(12, "Hell Sloth 1", HELL_FILE_SETS),
    e(13, "Hell Sloth 2", HELL_FILE_SETS),
    e(14, "Hell Sloth 3", HELL_FILE_SETS),
    e(15, "Hell Sloth 4", HELL_FILE_SETS),
    e(16, "Hell Wrath 1", HELL_FILE_SETS),
    e(17, "Hell Wrath 2", HELL_FILE_SETS),
    e(18, "Hell Wrath 3", HELL_FILE_SETS),
    e(19, "Hell Wrath 4", HELL_FILE_SETS),
    e(20, "Hell Greed 1", HELL_FILE_SETS),
    e(21, "Hell Greed 2", HELL_FILE_SETS),
    e(22, "Hell Greed 3", HELL_FILE_SETS),
    e(23, "Hell Greed 4", HELL_FILE_SETS),
    e(24, "Abyss", &[1]),
    e(25, "Envy", &[2]),
    // Added after the first enemizer test; Crimson only kept these out of its LDK mode
    e_plain(26, "Hell Vanguard", &[3]),
    e(28, "Arachne", &[5]),
    e(29, "The Fallen", &[6]),
    with_variant(e_plain(30, "Dullahan", &[7]), 0), // 0 fights the player
    with_variant(e_plain(31, "Enigma", &[8]), 1), // what the game uses for Enigmas
    e_plain(34, "Soul Eater", &[11]), // needs SOUL_EATER_VISIBLE_PATCH
    // Crimson's notes say it crashes in collision code (in LDK mode); worked in testing
    e_plain(32, "Blood-Goyle", &[9]),
    // Test only (enemizer_force.txt). Their own spawns are never swapped, so the chessboard
    // puzzle and boss fights stay as they are; these test them appearing in other rooms.
    spawn_only(35, "Damned Chessmen Pawn", &[12]),
    spawn_only(36, "Damned Chessmen Knight", &[12]),
    spawn_only(37, "Damned Chessmen Bishop", &[12]),
    spawn_only(38, "Damned Chessmen Rook", &[12]),
    boss(test_only(39, "Damned Chessmen Queen", &[13])),
    boss(test_only(40, "Damned Chessmen King", &[13])),
    boss(test_only(41, "Gigapede", &[14])),
    boss(test_only(43, "Cerberus", &[16])),
    boss(test_only(45, "Agni & Rudra", &[18])), // the pair crashes when one dies (combine event)
    boss(test_only(46, "Agni & Rudra Black", &[18])),
    boss(test_only(47, "Agni & Rudra Red", &[18])), // same as Black, kept out of seeds
    boss(test_only(48, "Agni & Rudra Blue", &[18])),
    boss(test_only(49, "Nevan", &[19])),
    boss(test_only(50, "Geryon", &[20])),
    boss(test_only(51, "Beowulf", &[21])),
    boss(test_only(52, "Doppelganger", &[22])),
    boss(test_only(53, "Arkham", &[23])),
    boss(test_only(55, "Lady", &[25])),
    // The variant picks which Vergil fight it is. 58 alone in enemizer_force.txt is variant 2
    // (what Crimson spawns); 58:0, 58:1 and 58:2 pick one.
    boss(with_variant(test_only(58, "Vergil 3 (Mission 20)", &[26]), 2)),
    boss(with_variant(test_only(58, "Vergil 1 (Mission 7)", &[26]), 0)),
    boss(with_variant(test_only(58, "Vergil 2 (Mission 13)", &[26]), 1)),
    boss(test_only(62, "Jester", &[27])),
];
// Never swapped either way: Leviathan. Chessmen and bosses above are test-only for now.

/// Soul Eaters only turn visible when their room's logic says so; spawned anywhere else they
/// could stay invisible (unkillable). Crimson's patch: dmc3.exe+E94E2 jne -> jmp, always visible.
const SOUL_EATER_VISIBLE_PATCH: usize = 0xE94E2;
static SOUL_EATER_PATCHED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
fn patch_soul_eater_visibility() {
    if !SOUL_EATER_PATCHED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        unsafe { crate::utilities::replace_single_byte_with_base_addr(SOUL_EATER_VISIBLE_PATCH, 0xEB) };
        log::info!("Enemizer: Soul Eaters are always visible");
    }
}

/// Crimson's "Disable Boss Camera": dmc3.exe+55FD2 sets the boss camera target
/// (mov [rbx+498],rax / mov [rbx+4B0],r12); NOP those 14 bytes. On while a swapped-in boss is in
/// the room, off again on the next room change so real boss fights keep their camera.
const BOSS_CAMERA_PATCH: usize = 0x55FD2;
const BOSS_CAMERA_ORIGINAL: [u8; 14] =
    [0x48, 0x89, 0x83, 0x98, 0x04, 0x00, 0x00, 0x4C, 0x89, 0xA3, 0xB0, 0x04, 0x00, 0x00];
static BOSS_CAMERA_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
fn set_boss_camera_off(off: bool) {
    if BOSS_CAMERA_OFF.swap(off, std::sync::atomic::Ordering::SeqCst) == off {
        return;
    }
    for (i, byte) in BOSS_CAMERA_ORIGINAL.iter().enumerate() {
        let value = if off { 0x90 } else { *byte };
        unsafe { crate::utilities::replace_single_byte_with_base_addr(BOSS_CAMERA_PATCH + i, value) };
    }
    log::info!("Enemizer: boss camera {}", if off { "off (boss swapped into this room)" } else { "back on" });
}

/// Test switch: if enemizer_force.txt (next to the game) holds an enemy id from POOL, every
/// replaceable spawn becomes that enemy. Read again on every room change.
/// Index into POOL, plus a variant to use instead of the entry's. The file holds an id, or
/// id:variant (an entry with that variant if there is one, otherwise the enemy with that variant).
static FORCED_ENEMY: Mutex<Option<(usize, Option<u32>)>> = Mutex::new(None);
fn read_forced_enemy() {
    let path = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("enemizer_force.txt")));
    let forced = path
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|text| {
            let text = text.trim().to_string();
            let (id, variant) = match text.split_once(':') {
                Some((id, variant)) => (id.trim().parse::<u32>().ok()?, Some(variant.trim().parse::<u32>().ok()?)),
                None => (text.parse::<u32>().ok()?, None),
            };
            match POOL.iter().position(|e| e.id == id && variant.is_some() && e.variant == variant) {
                Some(index) => Some((index, None)),
                None => POOL.iter().position(|e| e.id == id).map(|index| (index, variant)),
            }
        });
    let mut current = FORCED_ENEMY.lock().unwrap_or_else(|e| e.into_inner());
    if *current != forced {
        match forced {
            Some((index, variant)) => log::warn!(
                "Enemizer test: every randomizable spawn is now {} ({}){}",
                POOL[index].name,
                POOL[index].id,
                variant.map_or(String::new(), |v| format!(" with variant {}", v))
            ),
            None => log::info!("Enemizer test: forced enemy off"),
        }
    }
    *current = forced;
}

fn pool_enemy(id: u32) -> Option<&'static PoolEnemy> {
    POOL.iter().find(|e| e.id == id)
}

/// Spawn numbering for the current room (resets when the mission or room changes)
struct RoomState {
    mission: u32,
    room: i32,
    spawns: u32,
    /// Bosses swapped into this room so far (3+ bosses alive at once overflow something in the
    /// game, seen with Beowulf, Cerberus and Arkham), capped at MAX_BOSSES_PER_ROOM
    bosses: u32,
}
const MAX_BOSSES_PER_ROOM: u32 = 1;
static ROOM_STATE: Mutex<RoomState> =
    Mutex::new(RoomState { mission: 0, room: -1, spawns: 0, bosses: 0 });

/// Called when a room loads (including reloading the same room): restarts the spawn numbering
pub(crate) fn reset_room() {
    let mut state = ROOM_STATE.lock().unwrap_or_else(|e| e.into_inner());
    *state = RoomState { mission: 0, room: -1, spawns: 0, bosses: 0 };
    set_boss_camera_off(false);
}

pub(crate) unsafe fn create_hooks() -> Result<(), MH_STATUS> {
    unsafe {
        create_hook!(
            SPAWN_ENEMY_ADDR,
            spawn_enemy_hook,
            ORIGINAL_SPAWN_ENEMY,
            "Spawn enemy"
        );
    }
    Ok(())
}

extern "C" fn spawn_enemy_hook(this: usize, data: usize) -> usize {
    let Some(orig) = ORIGINAL_SPAWN_ENEMY.get() else {
        return 0;
    };
    if data == 0 {
        return unsafe { orig(this, data) };
    }
    let enemy_ptr = data as *mut u32;
    let enemy = unsafe { enemy_ptr.read_unaligned() };
    let variant = unsafe { ((data + 0x28) as *const u32).read_unaligned() };
    let spawn_method = unsafe { ((data + 0x22) as *const u16).read_unaligned() };
    let position = unsafe { ((data + 0x10) as *const [f32; 4]).read_unaligned() };

    let (mission, room) = SessionData::with_read(|s| (s.mission, s.room)).unwrap_or((0, -1));
    let spawn_number = {
        let mut state = ROOM_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if state.mission != mission || state.room != room {
            *state = RoomState { mission, room, spawns: 0, bosses: 0 };
            read_forced_enemy();
            log::debug!(
                "Enemizer: room M{} R{}, game's loaded enemy file sets {:?}, all enemy files ready: {}",
                mission,
                room,
                enemy_files::loaded_file_sets(),
                enemy_files::ready()
            );
        }
        state.spawns += 1;
        state.spawns
    };

    // Research logging: every spawn, so we can map each room's enemies
    log::debug!(
        "Enemy spawn: M{} R{} #{} enemy {} ({}) variant {} method {} at ({:.0}, {:.0}, {:.0})",
        mission,
        room,
        spawn_number,
        enemy,
        pool_enemy(enemy).map_or("not randomized", |e| e.name),
        variant,
        spawn_method,
        position[0],
        position[1],
        position[2]
    );

    // Research: the whole 128-byte spawn data, to find fields like the Arachne "mother" flag
    {
        let mut raw = [0u8; 128];
        if crate::skill_manager::safe_read(data, &mut raw) {
            let hex: Vec<String> = raw.chunks(4).map(|w| format!("{:02X}{:02X}{:02X}{:02X}", w[0], w[1], w[2], w[3])).collect();
            log::debug!("Spawn data M{} R{} #{}: {}", mission, room, spawn_number, hex.join(" "));
        }
    }

    let Some((pick, variant_override, use_all_files)) = pick_replacement(enemy, mission, room, position) else {
        return unsafe { orig(this, data) };
    };
    if pick.boss {
        let mut state = ROOM_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if state.bosses >= MAX_BOSSES_PER_ROOM {
            log::debug!(
                "Enemizer: M{} R{} #{} stays as it is (already {} swapped-in boss in this room)",
                mission,
                room,
                spawn_number,
                state.bosses
            );
            return unsafe { orig(this, data) };
        }
        state.bosses += 1;
        drop(state);
        set_boss_camera_off(true);
    }
    let new_enemy = pick.id;
    let method_ptr = (data + 0x22) as *mut u16;
    let variant_ptr = (data + 0x28) as *mut u32;
    let plain = pick.plain_spawn;
    let new_variant = variant_override.or(pick.variant).unwrap_or(variant);
    log::debug!(
        "Enemizer: M{} R{} #{} {} -> {} (spawn method {}, variant {})",
        mission,
        room,
        spawn_number,
        pool_enemy(enemy).map_or("?", |e| e.name),
        pick.name,
        if plain { 0 } else { spawn_method },
        new_variant
    );
    unsafe {
        enemy_ptr.write_unaligned(new_enemy);
        if plain {
            method_ptr.write_unaligned(0);
        }
        variant_ptr.write_unaligned(new_variant);
        let res = if use_all_files {
            enemy_files::with_all_enemy_files(|| orig(this, data))
        } else {
            orig(this, data)
        };
        // Put the room's own spawn data back the way it was
        enemy_ptr.write_unaligned(enemy);
        method_ptr.write_unaligned(spawn_method);
        variant_ptr.write_unaligned(variant);
        if res == 0 {
            log::warn!("Enemizer: the game didn't spawn {}", new_enemy);
        }
        res
    }
}

/// Picks the replacement for a spawn, or None to leave it as it is. The bool says whether it needs
/// our full set of enemy files swapped in.
fn pick_replacement(
    enemy: u32,
    mission: u32,
    room: i32,
    position: [f32; 4],
) -> Option<(&'static PoolEnemy, Option<u32>, bool)> {
    let (mode, seed) = {
        let mapping = MAPPING.read().ok()?;
        let mapping = mapping.as_ref()?;
        (mapping.enemy_randomizer, mapping.enemizer_seed)
    };
    if mission == 0 {
        return None;
    }
    let forced = *FORCED_ENEMY.lock().unwrap_or_else(|e| e.into_inner());
    if forced.is_none() && mode == MODE_OFF {
        return None;
    }
    if !pool_enemy(enemy)?.replaceable {
        return None;
    }

    enemy_files::start_loading();
    let all_files = enemy_files::ready();
    if let Some((index, variant_override)) = forced {
        let forced = &POOL[index];
        if forced.id == 34 {
            patch_soul_eater_visibility();
        }
        let has_files = all_files
            || enemy_files::loaded_file_sets()
                .is_some_and(|loaded| forced.file_sets.iter().any(|set| loaded.contains(set)));
        return has_files.then_some((forced, variant_override, all_files));
    }
    let choices: Vec<&'static PoolEnemy> = if all_files {
        POOL.iter().filter(|e| e.spawnable).collect()
    } else {
        // Not ready yet: only enemies whose files the game itself has loaded
        let loaded = enemy_files::loaded_file_sets()?;
        POOL.iter()
            .filter(|e| e.spawnable && e.file_sets.iter().any(|set| loaded.contains(set)))
            .collect()
    };
    if choices.len() < 2 {
        return None;
    }

    let key = match mode {
        MODE_PER_TYPE => enemy as u64,
        // The spawn point from the room's spawn data, rounded to 10 units so float noise can't
        // change the pick. Two spawns of the same enemy at the same spot get the same pick.
        MODE_MIXED => {
            let x = (position[0] / 10.0).round() as i32 as u32 as u64;
            let y = (position[1] / 10.0).round() as i32 as u32 as u64;
            let z = (position[2] / 10.0).round() as i32 as u32 as u64;
            mix(enemy as u64 ^ mix(x ^ mix(y ^ mix(z ^ 0x1_0000_0000))))
        }
        _ => return None,
    };
    let hash = mix(seed ^ mix((mission as u64) << 48 ^ (room as u32 as u64) << 32 ^ key));
    let pick = choices[(hash % choices.len() as u64) as usize];
    if pick.id == 34 {
        patch_soul_eater_visibility();
    }
    Some((pick, None, all_files))
}

/// splitmix64 finalizer
fn mix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// For the hook list (enable/disable with the other hooks)
pub(crate) const HOOK_ADDRESSES: [usize; 1] = [SPAWN_ENEMY_ADDR];
