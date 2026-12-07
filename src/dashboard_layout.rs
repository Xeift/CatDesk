use ratatui::layout::Rect;
use serde::{Deserialize, Serialize};

const SCALE: u32 = 10_000;
const DIVIDER: u16 = 1;
const CLASSIC_STATUS_MIN: u16 = 12;
const CLASSIC_LOGS_MIN: u16 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Panel {
    Status,
    Router,
    Logs,
    Mascot,
}

impl Panel {
    fn minimum(self) -> (u16, u16) {
        match self {
            Self::Status => (26, 6),
            Self::Router => (29, 6),
            Self::Logs => (24, 4),
            Self::Mascot => (30, 7),
        }
    }

    fn bit(self) -> u8 {
        match self {
            Self::Status => 1,
            Self::Router => 2,
            Self::Logs => 4,
            Self::Mascot => 8,
        }
    }
}

/// A horizontal split divides the available width; a vertical split divides height.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SplitAxis {
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dock {
    Center,
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum Node {
    Pane {
        panel: Panel,
    },
    Split {
        axis: SplitAxis,
        ratio: u16,
        first: Box<Node>,
        second: Box<Node>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashboardLayout {
    root: Node,
    #[serde(
        rename = "mascotRatio",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    mascot_ratio: Option<u16>,
    #[serde(rename = "mascotHidden", default, skip_serializing_if = "is_false")]
    mascot_hidden: bool,
}

/// The untagged representation preserves the original tiled configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DashboardPreference {
    Tiled(DashboardLayout),
    Classic {
        #[serde(
            rename = "statusRatio",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        status_ratio: Option<u16>,
        #[serde(
            rename = "mascotRatio",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        mascot_ratio: Option<u16>,
        #[serde(rename = "mascotHidden", default, skip_serializing_if = "is_false")]
        mascot_hidden: bool,
    },
}

impl DashboardPreference {
    pub fn is_valid(&self) -> bool {
        match self {
            Self::Tiled(layout) => layout.is_valid(),
            Self::Classic {
                status_ratio,
                mascot_ratio,
                mascot_hidden,
            } => {
                (*mascot_hidden || status_ratio.is_some() || mascot_ratio.is_some())
                    && valid_ratio(*status_ratio)
                    && valid_ratio(*mascot_ratio)
            }
        }
    }

    pub fn hidden_panels(&self) -> Vec<Panel> {
        match self {
            Self::Tiled(layout) => [Panel::Status, Panel::Router, Panel::Logs, Panel::Mascot]
                .into_iter()
                .filter(|&panel| {
                    !layout.contains_panel(panel)
                        && (panel != Panel::Mascot || layout.mascot_hidden)
                })
                .collect(),
            Self::Classic {
                mascot_hidden: true,
                ..
            } => vec![Panel::Mascot],
            Self::Classic { .. } => Vec::new(),
        }
    }

    pub fn allows_attached_mascot(&self) -> bool {
        match self {
            Self::Tiled(layout) => layout.allows_attached_mascot(),
            Self::Classic { mascot_hidden, .. } => !mascot_hidden,
        }
    }

    pub fn classic_status_height(&self, body_height: u16) -> Option<u16> {
        let Self::Classic {
            status_ratio: Some(status_ratio),
            ..
        } = self
        else {
            return None;
        };
        if !self.is_valid() || body_height < CLASSIC_STATUS_MIN + CLASSIC_LOGS_MIN {
            return None;
        }
        Some(
            split_cells(body_height, *status_ratio)
                .clamp(CLASSIC_STATUS_MIN, body_height - CLASSIC_LOGS_MIN),
        )
    }

    pub fn classic_from_height(body_height: u16, status_height: u16) -> Option<Self> {
        Self::with_classic_height(None, body_height, status_height)
    }

    pub fn with_classic_height(
        previous: Option<&Self>,
        body_height: u16,
        status_height: u16,
    ) -> Option<Self> {
        if body_height < CLASSIC_STATUS_MIN + CLASSIC_LOGS_MIN {
            return None;
        }
        let status_height = status_height.clamp(CLASSIC_STATUS_MIN, body_height - CLASSIC_LOGS_MIN);
        let (_, mascot_ratio, mascot_hidden) = Self::classic_settings(previous);
        Some(Self::Classic {
            status_ratio: Some(ratio_for_cells(status_height, body_height)),
            mascot_ratio,
            mascot_hidden,
        })
    }

    pub fn with_attached_mascot_width(
        previous: Option<&Self>,
        total_width: u16,
        mascot_width: u16,
    ) -> Option<Self> {
        let min_mascot = Panel::Mascot.minimum().0;
        let max_mascot = total_width.checked_sub(Panel::Status.minimum().0)?;
        if max_mascot < min_mascot {
            return None;
        }
        let ratio = Some(ratio_for_cells(
            mascot_width.clamp(min_mascot, max_mascot),
            total_width,
        ));
        if let Some(Self::Tiled(layout)) = previous {
            let mut layout = layout.clone();
            layout.mascot_ratio = ratio;
            return Some(Self::Tiled(layout));
        }
        let (status_ratio, _, mascot_hidden) = Self::classic_settings(previous);
        Some(Self::Classic {
            status_ratio,
            mascot_ratio: ratio,
            mascot_hidden,
        })
    }

    pub fn attached_mascot_width(&self, total_width: u16) -> Option<u16> {
        let (_, mascot_ratio, _) = Self::classic_settings(Some(self));
        let ratio = mascot_ratio.filter(|ratio| valid_ratio(Some(*ratio)))?;
        let min_mascot = Panel::Mascot.minimum().0;
        let max_mascot = total_width.checked_sub(Panel::Status.minimum().0)?;
        (max_mascot >= min_mascot)
            .then(|| split_cells(total_width, ratio).clamp(min_mascot, max_mascot))
    }

    pub fn with_attached_mascot_hidden(previous: Option<&Self>, hidden: bool) -> Option<Self> {
        if let Some(Self::Tiled(layout)) = previous {
            let mut layout = layout.clone();
            layout.mascot_hidden = hidden;
            return Some(Self::Tiled(layout));
        }
        let (status_ratio, mascot_ratio, _) = Self::classic_settings(previous);
        (hidden || status_ratio.is_some() || mascot_ratio.is_some()).then_some(Self::Classic {
            status_ratio,
            mascot_ratio,
            mascot_hidden: hidden,
        })
    }

    fn classic_settings(previous: Option<&Self>) -> (Option<u16>, Option<u16>, bool) {
        match previous {
            Some(Self::Classic {
                status_ratio,
                mascot_ratio,
                mascot_hidden,
            }) => (*status_ratio, *mascot_ratio, *mascot_hidden),
            Some(Self::Tiled(layout)) => (None, layout.mascot_ratio, layout.mascot_hidden),
            None => (None, None, false),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Branch {
    First,
    Second,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Divider {
    pub area: Rect,
    pub axis: SplitAxis,
    path: Vec<Branch>,
    parent: Rect,
    first_min: u16,
    second_min: u16,
}

impl Divider {
    // Resizing changes the divider's rectangle, not its node in the split tree.
    pub fn same_split(&self, other: &Self) -> bool {
        self.axis == other.axis && self.path == other.path
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DashboardGeometry {
    panels: Vec<(Panel, Rect)>,
    pub dividers: Vec<Divider>,
}

impl Default for DashboardLayout {
    fn default() -> Self {
        Self {
            root: Node::split(
                SplitAxis::Vertical,
                6_300,
                Node::split(
                    SplitAxis::Horizontal,
                    4_500,
                    Node::pane(Panel::Status),
                    Node::pane(Panel::Router),
                ),
                Node::pane(Panel::Logs),
            ),
            mascot_ratio: None,
            mascot_hidden: false,
        }
    }
}

impl DashboardLayout {
    pub fn stacked() -> Self {
        Self {
            root: Node::split(
                SplitAxis::Vertical,
                7_000,
                Node::split(
                    SplitAxis::Vertical,
                    5_000,
                    Node::pane(Panel::Status),
                    Node::pane(Panel::Router),
                ),
                Node::pane(Panel::Logs),
            ),
            mascot_ratio: None,
            mascot_hidden: false,
        }
    }

    /// Seed the tiled editor from the absolute start rows in the classic view.
    /// The tiled divider consumes the cell before the next panel starts.
    pub fn from_stacked_positions(body: Rect, router_y: u16, logs_y: u16) -> Option<Self> {
        let mut layout = Self::stacked();
        let stacked = layout.geometry(body).is_some();
        if !stacked {
            layout = Self::default();
        }
        let logs_divider = layout.geometry(body)?.dividers.first()?.clone();
        layout.resize(&logs_divider, body.x, logs_y.saturating_sub(DIVIDER));
        if stacked {
            let router_divider = layout.geometry(body)?.dividers.get(1)?.clone();
            layout.resize(&router_divider, body.x, router_y.saturating_sub(DIVIDER));
        }
        Some(layout)
    }

    pub fn is_valid(&self) -> bool {
        self.root.valid_panels(0).is_some() && valid_ratio(self.mascot_ratio)
    }

    pub fn contains_panel(&self, panel: Panel) -> bool {
        self.root
            .valid_panels(0)
            .is_some_and(|panels| panels & panel.bit() != 0)
    }

    pub fn allows_attached_mascot(&self) -> bool {
        !self.mascot_hidden
            && self.contains_panel(Panel::Status)
            && !self.contains_panel(Panel::Mascot)
    }

    pub fn remove_panel(&mut self, panel: Panel) -> bool {
        if !self.is_valid() {
            return false;
        }
        if !self.contains_panel(panel) {
            if panel == Panel::Mascot && self.allows_attached_mascot() {
                self.mascot_hidden = true;
                return true;
            }
            return false;
        }
        let Some(root) = self.root.clone().remove(panel) else {
            return false;
        };
        self.root = root;
        if panel == Panel::Mascot {
            self.mascot_hidden = true;
        }
        true
    }

    pub fn restore_panel(&mut self, panel: Panel, body: Rect) -> bool {
        if !self.is_valid() || self.contains_panel(panel) {
            return false;
        }
        let candidates = match panel {
            Panel::Status => [
                (Panel::Router, Dock::Top),
                (Panel::Logs, Dock::Top),
                (Panel::Mascot, Dock::Left),
            ],
            Panel::Router => [
                (Panel::Status, Dock::Bottom),
                (Panel::Logs, Dock::Top),
                (Panel::Mascot, Dock::Left),
            ],
            Panel::Logs => [
                (Panel::Router, Dock::Bottom),
                (Panel::Status, Dock::Bottom),
                (Panel::Mascot, Dock::Bottom),
            ],
            Panel::Mascot => [
                (Panel::Status, Dock::Right),
                (Panel::Router, Dock::Right),
                (Panel::Logs, Dock::Right),
            ],
        };
        for (target, preferred) in candidates {
            if !self.contains_panel(target) {
                continue;
            }
            for edge in [preferred, Dock::Top, Dock::Bottom, Dock::Left, Dock::Right] {
                let mut next = self.clone();
                if panel == Panel::Mascot {
                    next.mascot_hidden = false;
                }
                if next.root.insert(panel, target, edge) && next.geometry(body).is_some() {
                    *self = next;
                    return true;
                }
            }
        }
        false
    }

    pub fn geometry(&self, area: Rect) -> Option<DashboardGeometry> {
        if !self.is_valid() {
            return None;
        }
        let (width, height) = self.root.minimum();
        if area.width < width || area.height < height {
            return None;
        }
        let mut geometry = DashboardGeometry::default();
        self.root.place(area, &mut Vec::new(), &mut geometry);
        Some(geometry)
    }

    /// Detach the mascot into a tiled pane right of Status. If the prospective
    /// layout cannot fit, keep the original tree untouched.
    pub fn add_attached_mascot(&mut self, body: Rect, width: u16) -> bool {
        if width == 0 || !self.is_valid() || !self.allows_attached_mascot() {
            return false;
        }
        let mut next = self.clone();
        if !next.root.insert(Panel::Mascot, Panel::Status, Dock::Right) {
            return false;
        }
        let Some(geometry) = next.geometry(body) else {
            return false;
        };
        let status = geometry
            .panel(Panel::Status)
            .expect("validated status pane");
        let mascot = geometry
            .panel(Panel::Mascot)
            .expect("validated mascot pane");
        let Some(divider) = geometry.dividers.iter().find(|divider| {
            divider.axis == SplitAxis::Horizontal
                && divider.area.x == status.right()
                && divider.area.right() == mascot.x
                && divider.area.y == mascot.y
                && divider.area.height == mascot.height
        }) else {
            return false;
        };
        let divider_x = mascot.right().saturating_sub(width).saturating_sub(DIVIDER);
        next.resize(divider, divider_x, divider.area.y);
        *self = next;
        true
    }

    /// Swap two panels, or remove one and insert it along an edge of the other.
    pub fn dock(&mut self, source: Panel, target: Panel, drop: Dock) -> bool {
        let Some(panels) = self.root.valid_panels(0) else {
            return false;
        };
        let involved = source.bit() | target.bit();
        if source == target || panels & involved != involved {
            return false;
        }
        let mut root = self.root.clone();
        if drop == Dock::Center {
            root.swap(source, target);
        } else {
            let Some(remainder) = root.remove(source) else {
                return false;
            };
            root = remainder;
            if !root.insert(source, target, drop) {
                return false;
            }
        }
        if root == self.root {
            return false;
        }
        self.root = root;
        true
    }

    /// Coordinates are terminal cells in the same space as the divider's geometry.
    pub fn resize(&mut self, divider: &Divider, x: u16, y: u16) -> bool {
        let Some(Node::Split { axis, ratio, .. }) = self.root.at_mut(&divider.path) else {
            return false;
        };
        if *axis != divider.axis {
            return false;
        }
        let (origin, length, pointer) = match axis {
            SplitAxis::Horizontal => (divider.parent.x, divider.parent.width, x),
            SplitAxis::Vertical => (divider.parent.y, divider.parent.height, y),
        };
        let usable = length.saturating_sub(DIVIDER);
        let end = usable.saturating_sub(divider.second_min);
        if end < divider.first_min || usable == 0 {
            return false;
        }
        let position = pointer.saturating_sub(origin).clamp(divider.first_min, end);
        if position == split_cells(usable, *ratio).clamp(divider.first_min, end) {
            return false;
        }
        let resized = ratio_for_cells(position, usable);
        if *ratio == resized {
            return false;
        }
        *ratio = resized;
        true
    }
}

impl DashboardGeometry {
    pub fn for_classic(status: Rect, router: Rect, logs: Rect) -> Self {
        Self {
            panels: [
                (Panel::Status, status),
                (Panel::Router, router),
                (Panel::Logs, logs),
            ]
            .into_iter()
            .filter(|(_, area)| area.width > 0 && area.height > 0)
            .collect(),
            dividers: Vec::new(),
        }
    }

    /// Layer an attached mascot in front of Status for pointer hit testing.
    pub fn with_attached_mascot(&self, area: Rect) -> Self {
        let mut geometry = self.clone();
        if area.width > 0 && area.height > 0 {
            geometry.panels.retain(|(panel, _)| *panel != Panel::Mascot);
            geometry.panels.insert(0, (Panel::Mascot, area));
        }
        geometry
    }

    pub fn panel(&self, panel: Panel) -> Option<Rect> {
        self.panels
            .iter()
            .find(|(id, _)| *id == panel)
            .map(|(_, area)| *area)
    }

    pub fn divider_at(&self, x: u16, y: u16) -> Option<Divider> {
        self.dividers
            .iter()
            .find(|divider| contains(divider.area, x, y))
            .cloned()
    }

    pub fn title_at(&self, x: u16, y: u16) -> Option<Panel> {
        let (panel, area) = self.pane_at(x, y)?;
        (y == area.y).then_some(panel)
    }

    fn pane_at(&self, x: u16, y: u16) -> Option<(Panel, Rect)> {
        self.panels
            .iter()
            .copied()
            .find(|&(_, area)| contains(area, x, y))
    }

    pub fn drop_target(&self, source: Panel, x: u16, y: u16) -> Option<(Panel, Dock)> {
        let (target, area) = self.pane_at(x, y)?;
        if target == source {
            return None;
        }
        if area.width < 2 || area.height < 2 {
            return Some((target, Dock::Center));
        }

        // Normalize distances so wide/short panes offer comparable docking zones.
        let horizontal = u32::from(area.width - 1);
        let vertical = u32::from(area.height - 1);
        let lx = u32::from(x - area.x);
        let ty = u32::from(y - area.y);
        let distances = [
            (lx * vertical, Dock::Left),
            ((horizontal - lx) * vertical, Dock::Right),
            (ty * horizontal, Dock::Top),
            ((vertical - ty) * horizontal, Dock::Bottom),
        ];
        let (distance, edge) = distances
            .into_iter()
            .min_by_key(|(distance, _)| *distance)?;
        Some((
            target,
            if u64::from(distance) * 4 <= u64::from(horizontal * vertical) {
                edge
            } else {
                Dock::Center
            },
        ))
    }
}

impl Node {
    fn pane(panel: Panel) -> Self {
        Self::Pane { panel }
    }

    fn split(axis: SplitAxis, ratio: u16, first: Self, second: Self) -> Self {
        Self::Split {
            axis,
            ratio,
            first: Box::new(first),
            second: Box::new(second),
        }
    }

    fn valid_panels(&self, depth: u8) -> Option<u8> {
        match self {
            Self::Pane { panel } => Some(panel.bit()),
            Self::Split {
                ratio,
                first,
                second,
                ..
            } => {
                if depth >= 3 || !(1..SCALE as u16).contains(ratio) {
                    return None;
                }
                let first = first.valid_panels(depth + 1)?;
                let second = second.valid_panels(depth + 1)?;
                (first & second == 0).then_some(first | second)
            }
        }
    }

    fn minimum(&self) -> (u16, u16) {
        match self {
            Self::Pane { panel } => panel.minimum(),
            Self::Split {
                axis,
                first,
                second,
                ..
            } => {
                let (aw, ah) = first.minimum();
                let (bw, bh) = second.minimum();
                match axis {
                    SplitAxis::Horizontal => (aw + DIVIDER + bw, ah.max(bh)),
                    SplitAxis::Vertical => (aw.max(bw), ah + DIVIDER + bh),
                }
            }
        }
    }

    fn place(&self, area: Rect, path: &mut Vec<Branch>, out: &mut DashboardGeometry) {
        match self {
            Self::Pane { panel } => out.panels.push((*panel, area)),
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => {
                let axis = *axis;
                let (aw, ah) = first.minimum();
                let (bw, bh) = second.minimum();
                let (length, first_min, second_min) = match axis {
                    SplitAxis::Horizontal => (area.width, aw, bw),
                    SplitAxis::Vertical => (area.height, ah, bh),
                };
                let usable = length - DIVIDER;
                let cells = split_cells(usable, *ratio).clamp(first_min, usable - second_min);
                let (a, divider, b) = match axis {
                    SplitAxis::Horizontal => (
                        Rect {
                            width: cells,
                            ..area
                        },
                        Rect {
                            x: area.x + cells,
                            width: DIVIDER,
                            ..area
                        },
                        Rect {
                            x: area.x + cells + DIVIDER,
                            width: usable - cells,
                            ..area
                        },
                    ),
                    SplitAxis::Vertical => (
                        Rect {
                            height: cells,
                            ..area
                        },
                        Rect {
                            y: area.y + cells,
                            height: DIVIDER,
                            ..area
                        },
                        Rect {
                            y: area.y + cells + DIVIDER,
                            height: usable - cells,
                            ..area
                        },
                    ),
                };
                out.dividers.push(Divider {
                    area: divider,
                    axis,
                    path: path.clone(),
                    parent: area,
                    first_min,
                    second_min,
                });
                path.push(Branch::First);
                first.place(a, path, out);
                path.pop();
                path.push(Branch::Second);
                second.place(b, path, out);
                path.pop();
            }
        }
    }

    fn at_mut(&mut self, path: &[Branch]) -> Option<&mut Self> {
        let Some((head, tail)) = path.split_first() else {
            return Some(self);
        };
        match self {
            Self::Split { first, second, .. } => match head {
                Branch::First => first.at_mut(tail),
                Branch::Second => second.at_mut(tail),
            },
            Self::Pane { .. } => None,
        }
    }

    fn swap(&mut self, source: Panel, target: Panel) {
        match self {
            Self::Pane { panel } if *panel == source => *panel = target,
            Self::Pane { panel } if *panel == target => *panel = source,
            Self::Pane { .. } => {}
            Self::Split { first, second, .. } => {
                first.swap(source, target);
                second.swap(source, target);
            }
        }
    }

    fn remove(self, source: Panel) -> Option<Self> {
        match self {
            Self::Pane { panel } => (panel != source).then_some(self),
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => match (first.remove(source), second.remove(source)) {
                (Some(first), Some(second)) => Some(Self::split(axis, ratio, first, second)),
                (Some(remaining), None) | (None, Some(remaining)) => Some(remaining),
                (None, None) => None,
            },
        }
    }

    fn insert(&mut self, source: Panel, target: Panel, drop: Dock) -> bool {
        match self {
            Self::Pane { panel } if *panel == target => {
                let (axis, first, second) = match drop {
                    Dock::Left => (SplitAxis::Horizontal, source, target),
                    Dock::Right => (SplitAxis::Horizontal, target, source),
                    Dock::Top => (SplitAxis::Vertical, source, target),
                    Dock::Bottom => (SplitAxis::Vertical, target, source),
                    Dock::Center => return false,
                };
                *self = Self::split(axis, 5_000, Self::pane(first), Self::pane(second));
                true
            }
            Self::Pane { .. } => false,
            Self::Split { first, second, .. } => {
                first.insert(source, target, drop) || second.insert(source, target, drop)
            }
        }
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn valid_ratio(ratio: Option<u16>) -> bool {
    ratio.is_none_or(|ratio| (1..SCALE as u16).contains(&ratio))
}

fn ratio_for_cells(cells: u16, usable: u16) -> u16 {
    ((u32::from(cells) * SCALE + u32::from(usable) / 2) / u32::from(usable)).clamp(1, SCALE - 1)
        as u16
}

fn split_cells(usable: u16, ratio: u16) -> u16 {
    ((u32::from(usable) * u32::from(ratio) + SCALE / 2) / SCALE) as u16
}

fn contains(area: Rect, x: u16, y: u16) -> bool {
    area.x <= x && x < area.right() && area.y <= y && y < area.bottom()
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect {
        x: 3,
        y: 5,
        width: 100,
        height: 30,
    };

    #[test]
    fn round_trips_nested_layout_with_resized_divider() {
        let mut layout = DashboardLayout::default();
        let divider = layout.geometry(AREA).unwrap().dividers[0].clone();
        assert!(layout.resize(&divider, AREA.x, AREA.y + 20));
        let encoded = toml::to_string(&layout).unwrap();
        let decoded: DashboardLayout = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded, layout);
        assert!(decoded.is_valid());
        let geometry = decoded.geometry(AREA).unwrap();
        assert_eq!(geometry.dividers[0].area.y, AREA.y + 20);
    }

    #[test]
    fn pane_and_divider_cells_partition_the_area() {
        let geometry = DashboardLayout::default().geometry(AREA).unwrap();
        for y in AREA.y..AREA.bottom() {
            for x in AREA.x..AREA.right() {
                let count = geometry
                    .panels
                    .iter()
                    .filter(|(_, area)| contains(*area, x, y))
                    .count()
                    + geometry
                        .dividers
                        .iter()
                        .filter(|divider| contains(divider.area, x, y))
                        .count();
                assert_eq!(count, 1, "wrong ownership at {x},{y}");
            }
        }
    }

    #[test]
    fn docking_swaps_and_inserts_on_edges() {
        let base = DashboardLayout::default();
        let original = base.geometry(AREA).unwrap();
        let mut swapped = base.clone();
        assert!(swapped.dock(Panel::Status, Panel::Router, Dock::Center));
        let geometry = swapped.geometry(AREA).unwrap();
        assert_eq!(geometry.panel(Panel::Router), original.panel(Panel::Status));
        let wide = Rect::new(3, 5, 140, 45);
        for edge in [Dock::Left, Dock::Right, Dock::Top, Dock::Bottom] {
            let mut layout = base.clone();
            assert!(layout.dock(Panel::Logs, Panel::Router, edge));
            let geometry = layout.geometry(wide).unwrap();
            let source = geometry.panel(Panel::Logs).unwrap();
            let target = geometry.panel(Panel::Router).unwrap();
            assert!(match edge {
                Dock::Left => source.right() + 1 == target.x,
                Dock::Right => target.right() + 1 == source.x,
                Dock::Top => source.bottom() + 1 == target.y,
                Dock::Bottom => target.bottom() + 1 == source.y,
                Dock::Center => false,
            });
        }
    }

    #[test]
    fn hit_tests_titles_dividers_center_and_edge() {
        let geometry = DashboardLayout::default().geometry(AREA).unwrap();
        let status = geometry.panel(Panel::Status).unwrap();
        assert_eq!(
            geometry.title_at(status.x + 2, status.y),
            Some(Panel::Status)
        );
        assert_eq!(geometry.title_at(status.x + 2, status.y + 1), None);
        let divider = &geometry.dividers[0];
        assert_eq!(
            geometry.divider_at(divider.area.x, divider.area.y),
            Some(divider.clone())
        );
        assert_eq!(
            geometry.drop_target(
                Panel::Logs,
                status.x + status.width / 2,
                status.y + status.height / 2
            ),
            Some((Panel::Status, Dock::Center))
        );
        assert_eq!(
            geometry.drop_target(Panel::Logs, status.x, status.y + status.height / 2),
            Some((Panel::Status, Dock::Left))
        );
        assert_eq!(
            geometry.drop_target(Panel::Status, status.x, status.y),
            None
        );
    }

    #[test]
    fn resize_clamps_at_minima_and_stacked_fits_narrower_terminal() {
        let mut layout = DashboardLayout::default();
        let geometry = layout.geometry(AREA).unwrap();
        let divider = geometry
            .dividers
            .iter()
            .find(|divider| divider.axis == SplitAxis::Horizontal)
            .unwrap();
        assert!(layout.resize(divider, 0, 0));
        assert_eq!(
            layout
                .geometry(AREA)
                .unwrap()
                .panel(Panel::Status)
                .unwrap()
                .width,
            26
        );
        assert!(!layout.resize(divider, 0, 0));
        assert!(layout.resize(divider, u16::MAX, 0));
        assert_eq!(
            layout
                .geometry(AREA)
                .unwrap()
                .panel(Panel::Router)
                .unwrap()
                .width,
            29
        );
        assert!(layout.geometry(Rect::new(0, 0, 80, 21)).is_some());
        assert!(layout.geometry(Rect::new(0, 0, 44, 21)).is_none());
        assert!(
            DashboardLayout::stacked()
                .geometry(Rect::new(0, 0, 44, 21))
                .is_some()
        );
        assert!(
            DashboardLayout::stacked()
                .geometry(Rect::new(0, 0, 28, 17))
                .is_none()
        );
    }

    #[test]
    fn dashboard_preference_is_compatible_with_existing_tiled_config() {
        #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
        struct Saved {
            #[serde(rename = "dashboardLayout")]
            layout: DashboardPreference,
        }
        let original = toml::to_string(&DashboardLayout::default()).unwrap();
        let parsed: DashboardPreference = toml::from_str(&original).unwrap();
        assert_eq!(
            parsed,
            DashboardPreference::Tiled(DashboardLayout::default())
        );
        assert_eq!(toml::to_string(&parsed).unwrap(), original);
        let saved = Saved {
            layout: DashboardPreference::classic_from_height(30, 19).unwrap(),
        };
        let encoded = toml::to_string(&saved).unwrap();
        assert!(encoded.contains("statusRatio = 6333"), "{encoded}");
        assert_eq!(toml::from_str::<Saved>(&encoded).unwrap(), saved);
        assert_eq!(saved.layout.classic_status_height(30), Some(19));
        assert_eq!(saved.layout.classic_status_height(60), Some(38));
        assert_eq!(saved.layout.classic_status_height(14), None);
        assert_eq!(DashboardPreference::classic_from_height(14, 12), None);
        assert_eq!(
            DashboardPreference::classic_from_height(20, 0)
                .unwrap()
                .classic_status_height(20),
            Some(12)
        );
        assert_eq!(
            DashboardPreference::classic_from_height(20, 20)
                .unwrap()
                .classic_status_height(20),
            Some(17)
        );
        assert!(
            !DashboardPreference::Classic {
                status_ratio: Some(0),
                mascot_ratio: None,
                mascot_hidden: false
            }
            .is_valid()
        );
    }

    #[test]
    fn classic_hits_existing_panes_without_allocating_dividers() {
        let status = Rect::new(3, 5, 50, 12);
        let router = Rect::new(3, 17, 50, 0);
        let logs = Rect::new(3, 17, 50, 6);
        let geometry = DashboardGeometry::for_classic(status, router, logs);
        assert!(geometry.dividers.is_empty());
        assert_eq!(geometry.panel(Panel::Router), None);
        assert_eq!(geometry.title_at(5, 17), Some(Panel::Logs));
        assert_eq!(geometry.title_at(5, 5), Some(Panel::Status));
        assert_eq!(
            geometry.drop_target(Panel::Logs, 20, 10),
            Some((Panel::Status, Dock::Center))
        );
    }

    #[test]
    fn stacking_from_classic_keeps_start_rows_where_minima_allow() {
        let geometry = DashboardLayout::from_stacked_positions(AREA, 17, 27)
            .unwrap()
            .geometry(AREA)
            .unwrap();
        assert_eq!(geometry.panel(Panel::Router).unwrap().y, 17);
        assert_eq!(geometry.panel(Panel::Logs).unwrap().y, 27);
        let geometry = DashboardLayout::from_stacked_positions(AREA, 8, 13)
            .unwrap()
            .geometry(AREA)
            .unwrap();
        assert_eq!(geometry.panel(Panel::Router).unwrap().y, AREA.y + 7);
        assert_eq!(geometry.panel(Panel::Logs).unwrap().y, AREA.y + 14);
        let short = Rect::new(2, 3, 80, 12);
        let geometry = DashboardLayout::from_stacked_positions(short, 9, 11)
            .unwrap()
            .geometry(short)
            .unwrap();
        assert_eq!(geometry.panel(Panel::Router).unwrap().y, short.y);
        assert_eq!(geometry.panel(Panel::Logs).unwrap().y, 11);
        assert!(DashboardLayout::from_stacked_positions(Rect::new(0, 0, 44, 12), 4, 8).is_none());
    }

    #[test]
    fn detached_mascot_preserves_width_and_can_move_and_round_trip() {
        let area = Rect::new(3, 5, 140, 40);
        let mut layout = DashboardLayout::stacked();
        assert!(layout.add_attached_mascot(area, 39));
        let geometry = layout.geometry(area).unwrap();
        let mascot = geometry.panel(Panel::Mascot).unwrap();
        let status = geometry.panel(Panel::Status).unwrap();
        assert_eq!(mascot.width, 39);
        assert_eq!(mascot.x, status.right() + DIVIDER);
        assert_eq!(mascot.y, status.y);
        assert!(!layout.add_attached_mascot(area, 43));

        assert!(layout.dock(Panel::Mascot, Panel::Logs, Dock::Left));
        let geometry = layout.geometry(area).unwrap();
        assert_eq!(
            geometry.panel(Panel::Mascot).unwrap().right() + DIVIDER,
            geometry.panel(Panel::Logs).unwrap().x
        );
        let encoded = toml::to_string(&DashboardPreference::Tiled(layout.clone())).unwrap();
        let decoded: DashboardPreference = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded, DashboardPreference::Tiled(layout));
        assert!(decoded.is_valid());
    }

    #[test]
    fn mascot_clamps_width_and_does_not_mutate_unfit_or_missing_panes() {
        let mut layout = DashboardLayout::stacked();
        let original = layout.clone();
        assert!(!layout.dock(Panel::Mascot, Panel::Logs, Dock::Center));
        assert!(!layout.dock(Panel::Logs, Panel::Mascot, Dock::Left));
        assert!(!layout.add_attached_mascot(Rect::new(0, 0, 56, 30), 31));
        assert_eq!(layout, original);
        let narrow = Rect::new(0, 0, 57, 30);
        assert!(layout.add_attached_mascot(narrow, 44));
        let geometry = layout.geometry(narrow).unwrap();
        assert_eq!(geometry.panel(Panel::Mascot).unwrap().width, 30);
        assert_eq!(geometry.panel(Panel::Status).unwrap().width, 26);
    }

    #[test]
    fn attached_mascot_takes_precedence_over_status_and_blocks_see_through() {
        let status = Rect::new(2, 2, 75, 18);
        let router = Rect::new(2, 20, 75, 8);
        let logs = Rect::new(2, 28, 75, 8);
        let mascot = Rect::new(42, 2, 35, 12);
        let classic = DashboardGeometry::for_classic(status, router, logs);
        let attached = classic.with_attached_mascot(mascot);
        assert_eq!(classic.panel(Panel::Mascot), None);
        assert_eq!(attached.title_at(46, 2), Some(Panel::Mascot));
        assert_eq!(attached.title_at(24, 2), Some(Panel::Status));
        assert_eq!(
            attached.drop_target(Panel::Logs, 58, 7),
            Some((Panel::Mascot, Dock::Center))
        );
        assert_eq!(attached.drop_target(Panel::Mascot, 58, 7), None);
        assert_eq!(attached.dividers, classic.dividers);
    }

    #[test]
    fn removes_and_restores_nonempty_unique_tiles() {
        let mut layout = DashboardLayout::default();
        assert!(layout.remove_panel(Panel::Router));
        assert!(layout.remove_panel(Panel::Status));
        assert!(layout.contains_panel(Panel::Logs));
        assert!(!layout.remove_panel(Panel::Logs));
        assert_eq!(
            DashboardPreference::Tiled(layout.clone()).hidden_panels(),
            vec![Panel::Status, Panel::Router]
        );
        let saved = layout.clone();
        assert!(!layout.restore_panel(Panel::Router, Rect::new(0, 0, 20, 8)));
        assert_eq!(layout, saved);
        let narrow = Rect::new(0, 0, 45, 24);
        assert!(layout.restore_panel(Panel::Router, narrow));
        assert!(layout.restore_panel(Panel::Status, narrow));
        assert!(!layout.restore_panel(Panel::Status, narrow));
        assert!(
            DashboardPreference::Tiled(layout.clone())
                .hidden_panels()
                .is_empty()
        );
        assert!(layout.geometry(narrow).is_some());
    }

    #[test]
    fn attached_mascot_hide_and_restore_preserve_other_classic_settings() {
        let old: DashboardPreference = toml::from_str("statusRatio = 6333").unwrap();
        assert_eq!(old.classic_status_height(30), Some(19));
        let resized = DashboardPreference::with_attached_mascot_width(Some(&old), 110, 38).unwrap();
        let hidden =
            DashboardPreference::with_attached_mascot_hidden(Some(&resized), true).unwrap();
        assert!(!hidden.allows_attached_mascot());
        assert_eq!(hidden.hidden_panels(), vec![Panel::Mascot]);
        let taller = DashboardPreference::with_classic_height(Some(&hidden), 30, 25).unwrap();
        assert_eq!(taller.classic_status_height(30), Some(25));
        assert_eq!(taller.attached_mascot_width(110), Some(38));
        assert_eq!(taller.attached_mascot_width(56), Some(30));
        assert_eq!(taller.attached_mascot_width(55), None);
        let shown = DashboardPreference::with_attached_mascot_hidden(Some(&taller), false).unwrap();
        assert!(shown.allows_attached_mascot());
        assert_eq!(shown.attached_mascot_width(110), Some(38));
        assert_eq!(shown.classic_status_height(30), Some(25));
        let only_hidden = DashboardPreference::with_attached_mascot_hidden(None, true).unwrap();
        assert_eq!(
            DashboardPreference::with_attached_mascot_hidden(Some(&only_hidden), false),
            None
        );
    }

    #[test]
    fn tiled_mascot_metadata_survives_roundtrip_and_controls_attachment() {
        let mut layout = DashboardLayout::stacked();
        assert!(layout.remove_panel(Panel::Router));
        assert!(layout.remove_panel(Panel::Mascot)); // It was attached, not tiled.
        assert!(!layout.add_attached_mascot(AREA, 40));
        let hidden = DashboardPreference::Tiled(layout);
        assert_eq!(hidden.hidden_panels(), vec![Panel::Router, Panel::Mascot]);
        let resized =
            DashboardPreference::with_attached_mascot_width(Some(&hidden), 100, 42).unwrap();
        let encoded = toml::to_string(&resized).unwrap();
        let decoded: DashboardPreference = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded, resized);
        assert_eq!(decoded.attached_mascot_width(100), Some(42));
        assert!(!decoded.allows_attached_mascot());
        let shown =
            DashboardPreference::with_attached_mascot_hidden(Some(&decoded), false).unwrap();
        assert!(shown.allows_attached_mascot());
        let DashboardPreference::Tiled(mut layout) = shown else {
            panic!("lost tile layout")
        };
        assert!(layout.add_attached_mascot(AREA, 42)); // Router still hidden.
        assert!(!layout.contains_panel(Panel::Router));
        assert!(layout.remove_panel(Panel::Mascot));
        assert!(layout.restore_panel(Panel::Mascot, AREA));
        assert!(layout.contains_panel(Panel::Mascot));
        assert_eq!(
            DashboardPreference::Tiled(layout).hidden_panels(),
            vec![Panel::Router]
        );
    }

    #[test]
    fn rejects_invalid_topologies_and_out_of_range_ratios() {
        let single = DashboardLayout {
            root: Node::pane(Panel::Status),
            mascot_ratio: None,
            mascot_hidden: false,
        };
        assert!(single.is_valid());
        let mut invalid = DashboardLayout::default();
        invalid.root.swap(Panel::Status, Panel::Router);
        if let Node::Split { ratio, .. } = &mut invalid.root {
            *ratio = 10_000;
        }
        assert!(!invalid.is_valid());
        assert!(invalid.geometry(AREA).is_none());
        let duplicate = DashboardLayout {
            root: Node::split(
                SplitAxis::Horizontal,
                5000,
                Node::pane(Panel::Status),
                Node::pane(Panel::Status),
            ),
            mascot_ratio: None,
            mascot_hidden: false,
        };
        assert!(!duplicate.is_valid());
    }
}
