//! `/project dashboard` and `/project list` as a chest. Bedrock players and the console get text.

use crate::{
    commands::{clean, duration, owner_name, rank, status_label},
    model::{Project, Status, format_id},
    player_id,
    state::{State, with},
    storage::now,
};
use pumpkin_plugin_api::{
    EventHandler, Inventory, ItemStack, Player, Screen, Server,
    common::NamedColor,
    events::{EventRef, InventoryClickEvent, InventoryCloseEvent, InventoryDragEvent},
    gui::Gui,
    scheduler,
    text::TextComponent,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

/// Projects on a page: what is inside the border.
const PER_PAGE: usize = 28;
const SLOTS: usize = 54;
const EMPTY: usize = 22;
const BACK: usize = 48;
const PAGE: usize = 49;
const NEXT: usize = 50;
/// The slots of the menu of one project.
const SMALL: usize = 27;
const ABOUT: usize = 4;
const DIRECTION: usize = 11;
const INFO: usize = 15;
const RETURN: usize = 22;
/// Characters in a line of a description.
const WIDTH: usize = 36;

/// What a chest shows.
#[derive(Clone)]
pub struct Listing {
    pub title: String,
    pub ids: Vec<u16>,
    /// From 1.
    pub page: usize,
    /// Most votes first, so places are shown.
    pub ranked: bool,
}

#[derive(Clone)]
struct Menu {
    inventory: Arc<Inventory>,
    listing: Listing,
    /// The project whose own menu this is. It was opened from the listing.
    project: Option<u16>,
}

static MENUS: Mutex<Option<HashMap<String, Menu>>> = Mutex::new(None);

fn menus<T>(f: impl FnOnce(&mut HashMap<String, Menu>) -> T) -> T {
    f(MENUS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default())
}
pub fn forget(id: &str) {
    menus(|m| m.remove(id));
}

/// A project as it is shown.
#[derive(Debug, PartialEq)]
struct Card {
    block: &'static str,
    title: String,
    fields: Vec<(&'static str, String)>,
    description: Vec<String>,
    pinned: bool,
    expired: bool,
}

fn block(status: Status) -> &'static str {
    match status {
        Status::Planned => "minecraft:light_blue_concrete",
        Status::Building => "minecraft:orange_concrete",
        Status::Done => "minecraft:lime_concrete",
        Status::Abandoned => "minecraft:gray_concrete",
    }
}

/// `world (minecraft:the_nether)` as `The Nether`.
pub fn dimension(name: &str) -> String {
    let name = name.rsplit_once('(').map_or(name, |(_, dimension)| dimension.trim_end_matches(')'));
    let name = name.rsplit(':').next().unwrap_or(name);
    let word = |word: &str| {
        let mut letters = word.chars();
        let first = letters.next().map(|c| c.to_uppercase().to_string());
        first.unwrap_or_default() + letters.as_str()
    };
    clean(name).split('_').map(word).collect::<Vec<_>>().join(" ")
}

fn wrap(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(line) if line.chars().count() + 1 + word.chars().count() <= WIDTH => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.to_owned()),
        }
    }
    lines
}

fn card(s: &State, id: u16, p: &Project, ranked: bool, time: u64) -> Card {
    let mut fields = vec![("ID", format_id(id))];
    if ranked {
        fields.push(("Rank", format!("#{}", rank(s, id))));
    }
    fields.extend([
        ("Status", status_label(p.status).to_owned()),
        ("Owner", clean(&owner_name(s, &p.owner_uuid, Some(p)))),
        ("Votes", p.voters.len().to_string()),
    ]);
    if let Some(region) = p.region() {
        let (x, z) = region.center_blocks();
        let (width, length) = region.dimensions();
        fields.extend([
            ("Location", format!("X {x}, Z {z}")),
            ("World", dimension(&region.name)),
            ("Size", format!("{width} × {length} chunks")),
        ]);
    }
    let expires = p.status != Status::Abandoned && !s.config.exempt.contains(&p.status);
    if let Some(until) = p.renew_by.filter(|_| expires) {
        fields.push(("Expires in", duration(until.saturating_sub(time))));
    }
    Card {
        block: block(p.status),
        title: clean(&p.title),
        fields,
        pinned: p.pinned,
        description: wrap(&clean(&p.description)),
        expired: p.status == Status::Abandoned && p.previous_status.is_some(),
    }
}

/// The page that exists closest to the one asked for, from 1, and how many there are.
fn page_of(page: usize, count: usize) -> (usize, usize) {
    let pages = count.div_ceil(PER_PAGE).max(1);
    (page.clamp(1, pages), pages)
}

/// The project in a slot, by its place on the page.
fn place(slot: usize) -> Option<usize> {
    let (row, column) = (slot / 9, slot % 9);
    ((1..5).contains(&row) && (1..8).contains(&column)).then(|| (row - 1) * 7 + column - 1)
}

pub fn line(text: &str, color: NamedColor) -> TextComponent {
    TextComponent::text(text).color_named(color).italic(false)
}

async fn item(kind: &str, name: TextComponent, lore: Vec<TextComponent>) -> ItemStack {
    let item = ItemStack::new(kind, 1);
    item.set_custom_name(Some(name)).await;
    if !lore.is_empty() {
        item.set_lore(lore).await;
    }
    item
}

async fn project(card: Card, hint: Option<&str>) -> ItemStack {
    let blank = || line("", NamedColor::Gray);
    let mut lore = Vec::new();
    lore.extend(card.description.iter().map(|text| line(text, NamedColor::Gray)));
    if !lore.is_empty() {
        lore.push(blank());
    }
    for (name, value) in &card.fields {
        let name = line(&format!("{name}: "), NamedColor::Gray);
        lore.push(name.add_child(line(value, NamedColor::White)));
    }
    if card.pinned {
        lore.push(line("Pinned", NamedColor::Aqua));
    }
    if card.expired {
        lore.push(line("Expired, anyone can delete it", NamedColor::Red));
    }
    if let Some(hint) = hint {
        lore.extend([blank(), line(hint, NamedColor::Yellow)]);
    }
    let item = item(card.block, line(&card.title, NamedColor::Gold).bold(true), lore).await;
    if card.pinned {
        item.set_enchantment_glint_override(Some(true)).await;
    }
    item
}

async fn border() -> ItemStack {
    item("minecraft:gray_stained_glass_pane", line(" ", NamedColor::Gray), vec![]).await
}

async fn fill(inventory: &Inventory, listing: &mut Listing) {
    let time = now();
    let (cards, page, pages) = with(|s| {
        s.expire(time);
        // Some may have been deleted since.
        listing.ids.retain(|id| s.projects.rows.contains_key(id));
        let (page, pages) = page_of(listing.page, listing.ids.len());
        let first = (page - 1) * PER_PAGE;
        let shown = listing.ids.iter().skip(first).take(PER_PAGE);
        let cards = shown.map(|id| card(s, *id, &s.projects.rows[id], listing.ranked, time));
        Ok((cards.collect::<Vec<_>>(), page, pages))
    })
    .unwrap_or_else(|_| (Vec::new(), 1, 1));
    listing.page = page;
    let count = listing.ids.len();
    let empty = cards.is_empty();
    let mut cards = cards.into_iter();
    for slot in 0..SLOTS {
        let item = if empty && slot == EMPTY {
            let hint = line("Create one with /project start <title>", NamedColor::Gray);
            Some(item("minecraft:paper", line("No projects", NamedColor::White), vec![hint]).await)
        } else if place(slot).is_some() {
            match cards.next() {
                Some(card) => Some(project(card, Some("Click to open")).await),
                None => None,
            }
        } else {
            Some(match slot {
                BACK if page > 1 => {
                    item("minecraft:arrow", line("Previous page", NamedColor::White), vec![]).await
                }
                NEXT if page < pages => {
                    item("minecraft:arrow", line("Next page", NamedColor::White), vec![]).await
                }
                PAGE => {
                    let plural = if count == 1 { "" } else { "s" };
                    let mut lore = vec![line(&format!("{count} project{plural}"), NamedColor::Gray)];
                    if listing.ranked {
                        lore.push(line("Sorted by votes", NamedColor::Gray));
                    }
                    let name = line(&format!("Page {page} of {pages}"), NamedColor::White);
                    item("minecraft:book", name, lore).await
                }
                _ => border().await,
            })
        };
        inventory.set_item(slot as u32, item).await;
    }
}

async fn chest(screen: Screen, title: &str) -> (Gui, Arc<Inventory>) {
    let gui = Gui::new(screen, TextComponent::text(title));
    gui.set_allow_grab_items(false).await;
    gui.set_allow_put_items(false).await;
    let inventory = Arc::new(gui.get_inventory().await);
    (gui, inventory)
}

/// The menu of one project.
async fn open_project(player: &Player, listing: Listing, id: u16) {
    let time = now();
    let found = with(|s| {
        Ok(s.projects.rows.get(&id).map(|p| (card(s, id, p, listing.ranked, time), p.placed)))
    });
    let Some((card, placed)) = found.ok().flatten() else {
        // Deleted since, so the list without it.
        return open(player, listing).await;
    };
    let (gui, inventory) = chest(Screen::Generic9x3, &card.title).await;
    let about = project(card, None).await;
    let option = |kind, name, text| {
        item(kind, line(name, NamedColor::Yellow), vec![line(text, NamedColor::Gray)])
    };
    let way = if placed { "Show an arrow to this project" } else { "This project is not placed" };
    inventory.set_item(ABOUT as u32, Some(about)).await;
    for slot in 0..SMALL {
        let item = match slot {
            ABOUT => continue,
            DIRECTION => option("minecraft:compass", "Direction", way).await,
            INFO => option("minecraft:book", "Info", "Show the details in chat").await,
            RETURN => item("minecraft:arrow", line("Back", NamedColor::White), vec![]).await,
            _ => border().await,
        };
        inventory.set_item(slot as u32, Some(item)).await;
    }
    player.open_gui(gui).await;
    let menu = Menu { inventory, listing, project: Some(id) };
    menus(|m| m.insert(player_id(player), menu));
}

pub async fn open(player: &Player, mut listing: Listing) {
    let (gui, inventory) = chest(Screen::Generic9x6, &listing.title).await;
    fill(&inventory, &mut listing).await;
    player.open_gui(gui).await;
    menus(|m| m.insert(player_id(player), Menu { inventory, listing, project: None }));
}

/// Closes the menu and runs a command. That can't happen while the server handles the click.
fn run(player: Player, command: String) {
    scheduler::schedule_delayed_task(1, move |_| async move {
        player.close_inventory().await;
        player.perform_command(command).await;
    });
}

async fn click(player: Player, slot: usize, mut menu: Menu) {
    if let Some(id) = menu.project {
        let id = format_id(id);
        match slot {
            DIRECTION => run(player, format!("project direction set {id}")),
            INFO => run(player, format!("project info {id}")),
            RETURN => {
                scheduler::schedule_delayed_task(1, move |_| async move {
                    open(&player, menu.listing).await;
                });
            }
            _ => {}
        }
        return;
    }
    let listing = &mut menu.listing;
    match slot {
        BACK if listing.page > 1 => listing.page -= 1,
        NEXT if listing.page < page_of(1, listing.ids.len()).1 => listing.page += 1,
        _ => {
            let at = place(slot).map(|at| (listing.page - 1) * PER_PAGE + at);
            if let Some(id) = at.and_then(|at| listing.ids.get(at).copied()) {
                scheduler::schedule_delayed_task(1, move |_| async move {
                    open_project(&player, menu.listing, id).await;
                });
            }
            return;
        }
    }
    fill(&menu.inventory, &mut menu.listing).await;
    menus(|m| {
        if let Some(open) = m.get_mut(&player_id(&player)) {
            *open = menu;
        }
    });
}

pub struct Click;
impl EventHandler<InventoryClickEvent> for Click {
    async fn handle(&self, _: Server, event: EventRef<'_, InventoryClickEvent>) {
        let Ok(e) = event.get() else { return };
        let Some(menu) = menus(|m| m.get(&player_id(&e.player)).cloned()) else { return };
        let slot = usize::try_from(e.raw_slot);
        _ = event.update(|e| e.cancelled = true);
        if let Ok(slot) = slot {
            click(e.player, slot, menu).await;
        }
    }
}
pub struct Drag;
impl EventHandler<InventoryDragEvent> for Drag {
    async fn handle(&self, _: Server, event: EventRef<'_, InventoryDragEvent>) {
        let Ok(e) = event.get() else { return };
        if menus(|m| m.contains_key(&player_id(&e.player))) {
            _ = event.update(|e| e.cancelled = true);
        }
    }
}
pub struct Close;
impl EventHandler<InventoryCloseEvent> for Close {
    async fn handle(&self, _: Server, event: EventRef<'_, InventoryCloseEvent>) {
        if let Ok(e) = event.get() {
            forget(&player_id(&e.player));
        }
    }
}

/// Closes every chest, as nothing would protect them once Atlas is unloaded.
pub async fn close_all(server: &Server) {
    let open = menus(std::mem::take);
    for player in server.get_all_players() {
        if open.contains_key(&player_id(&player)) {
            player.close_inventory().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        let places: Vec<_> = (0..SLOTS).filter_map(place).collect();
        assert_eq!(places, (0..PER_PAGE).collect::<Vec<_>>());
        assert_eq!((place(10), place(16), place(17), place(18), place(19)), (Some(0), Some(6), None, None, Some(7)));
        assert!([BACK, PAGE, NEXT].into_iter().all(|slot| place(slot).is_none()));
        assert!(place(EMPTY).is_some());
        assert_eq!((page_of(1, 0), page_of(9, 28), page_of(2, 29)), ((1, 1), (1, 1), (2, 2)));
    }

    #[test]
    fn texts() {
        assert_eq!(dimension("world (minecraft:the_nether)"), "The Nether");
        assert_eq!(dimension("world (minecraft:overworld)"), "Overworld");
        assert_eq!(dimension("arena"), "Arena");
        assert_eq!(wrap(""), Vec::<String>::new());
        let lines = wrap("A large mill by the river, with a storage room and a small farm behind it");
        assert_eq!(lines, ["A large mill by the river, with a", "storage room and a small farm behind", "it"]);
    }
}
