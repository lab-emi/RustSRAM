// SPDX-License-Identifier: Apache-2.0
//! A router on the track grid of the layers above the cells.
//!
//! A node is a crossing of a vertical and a horizontal track on one layer. Wires run only
//! in the preferred direction of their layer and change layer at nodes. Two rules make
//! every legal assignment of nodes to nets a legal layout once the wires are drawn by
//! [`crate::physical`]:
//!
//! * a node holds one net;
//! * along a track, nodes of different nets are separated by at least one free node, which
//!   leaves room for the end caps of the cuts and for the minimum-area extension of short
//!   wires.
//!
//! Nets are routed one after the other with a shortest-path search inside a window, and
//! conflicts are resolved by negotiation: a node wanted by several nets becomes more
//! expensive in every round until all but one net go elsewhere. Memory is a fixed number of
//! bytes per node, checked against a budget before anything is allocated; the search work
//! is bounded by an expansion budget.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use crate::GenError;
use crate::access::Access;

/// Tunable limits and costs of the router.
#[derive(Clone, Copy, Debug)]
pub struct RouteOptions {
    /// Routing layers above the pin layer that may be used.
    pub layers: u32,
    /// Cost of a layer change relative to one step along a track.
    pub via_cost: f32,
    /// Negotiation rounds after the first pass.
    pub max_iterations: u32,
    /// Largest grid in nodes (38 bytes each).
    pub max_nodes: usize,
    /// Node expansions over the whole run.
    pub max_expansions: u64,
}

impl Default for RouteOptions {
    fn default() -> Self {
        Self {
            layers: 3,
            via_cost: 3.0,
            max_iterations: 240,
            max_nodes: 32_000_000,
            max_expansions: 20_000_000_000,
        }
    }
}

/// The track grid.
#[derive(Clone, Debug)]
pub struct RouteGrid {
    /// Vertical tracks.
    pub nx: u32,
    /// Horizontal tracks.
    pub ny: u32,
    /// For each layer, whether its wires are vertical.
    pub vertical: Vec<bool>,
    /// Number of neighbouring nodes reserved along each track at a wire end.
    pub guard: Vec<u32>,
}

impl RouteGrid {
    /// Number of nodes.
    pub fn nodes(&self) -> usize {
        self.nx as usize * self.ny as usize * self.vertical.len()
    }

    /// The node at a track crossing.
    pub fn id(&self, layer: u32, ix: u32, iy: u32) -> u32 {
        (layer * self.ny + iy) * self.nx + ix
    }

    /// Layer and track indices of a node.
    pub fn split(&self, node: u32) -> (u32, u32, u32) {
        let ix = node % self.nx;
        let rest = node / self.nx;
        (rest / self.ny, ix, rest % self.ny)
    }

    /// The neighbours of a node along its track.
    pub fn along(&self, node: u32) -> impl Iterator<Item = u32> {
        let (layer, ix, iy) = self.split(node);
        let (at, length, step) = if self.vertical[layer as usize] {
            (iy, self.ny, self.nx)
        } else {
            (ix, self.nx, 1)
        };
        (1..=self.guard[layer as usize]).flat_map(move |gap| {
            [
                (at >= gap).then(|| node - gap * step),
                (at + gap < length).then(|| node + gap * step),
            ]
            .into_iter()
            .flatten()
        })
    }
}

/// A connection point of a net: one pin with the ways to reach it.
#[derive(Clone, Debug)]
pub struct Terminal {
    /// Name for diagnostics.
    pub name: String,
    /// Accesses on the lowest layer of the grid.
    pub candidates: Vec<Access>,
}

/// A net to route.
#[derive(Clone, Debug)]
pub struct NetTask {
    /// Net id of the design.
    pub net: u32,
    /// Name for diagnostics.
    pub name: String,
    /// Pins.
    pub terminals: Vec<Terminal>,
    /// Nodes that belong to the net before routing (a port stub), as `(layer, ix, iy)`.
    pub fixed: Vec<(u32, u32, u32)>,
}

/// The route of one net.
#[derive(Clone, Debug, Default)]
pub struct NetRoute {
    /// Net id of the design.
    pub net: u32,
    /// Nodes of the net, sorted.
    pub nodes: Vec<u32>,
    /// Cuts, each named by the lower of its two nodes, sorted.
    pub vias: Vec<u32>,
    /// The access chosen for each terminal, in task order.
    pub access: Vec<Access>,
}

/// What a routing run did.
#[derive(Clone, Debug, Default)]
pub struct RouteStats {
    /// Nets routed.
    pub nets: usize,
    /// Negotiation rounds used.
    pub iterations: u32,
    /// Node expansions.
    pub expansions: u64,
    /// Nodes occupied.
    pub nodes: usize,
    /// Cuts between routing layers.
    pub vias: usize,
    /// Routing layers above the pin layer that were available.
    pub layers: u32,
}

#[derive(PartialEq)]
struct Entry {
    f: f32,
    g: f32,
    node: u32,
}

impl Eq for Entry {}

impl Ord for Entry {
    fn cmp(&self, o: &Self) -> Ordering {
        // Smallest estimate first; the node id makes the order total and the run repeatable.
        o.f.total_cmp(&self.f).then_with(|| o.node.cmp(&self.node))
    }
}

impl PartialOrd for Entry {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

/// Added to a node another net's pin can be reached from.
const PIN_PENALTY: f32 = 2.0;
/// Present-congestion factor of the first pass and its growth per round.
const PRESENT_START: f32 = 0.6;
const PRESENT_GROWTH: f32 = 1.5;
/// Beyond this a shared node is as good as forbidden; larger factors only lose precision.
const PRESENT_MAX: f32 = 1.0e4;
/// Tracks added to the search window of a net each time it is routed again.
const WIDEN_STEP: u32 = 2;
/// History added to a node for every round it is in conflict.
const HISTORY_STEP: f32 = 0.4;
/// Search windows: tracks added around the two ends, tried in order before the whole grid.
const WINDOWS: [u32; 2] = [6, 40];
const CLOSED_TRACK_NODE: u32 = u32::MAX - 1;

/// The router state.
#[derive(Debug)]
pub struct Router {
    grid: RouteGrid,
    opts: RouteOptions,
    /// `net + 1` of the net that owns a node for good; 0 if none.
    hard: Vec<u32>,
    /// `net + 1` of the net whose pin is reached at a node; `u32::MAX` for several.
    soft: Vec<u32>,
    /// Routed nets on a node.
    count: Vec<u16>,
    /// XOR of `net + 1` over the routed nets on a node: the owner when `count` is 1.
    owner: Vec<u32>,
    history: Vec<f32>,
    dist: Vec<f32>,
    prev: Vec<u32>,
    seen: Vec<u32>,
    mark: Vec<u32>,
    search: u32,
    marker: u32,
    expansions: u64,
}

type Window = (u32, u32, u32, u32);

impl Router {
    /// A router on an empty grid.
    pub fn new(grid: RouteGrid, opts: RouteOptions) -> Result<Self, GenError> {
        let n = grid.nodes();
        if n > opts.max_nodes || n >= u32::MAX as usize {
            return Err(GenError::Route(format!(
                "the routing grid has {n} nodes, the budget is {}",
                opts.max_nodes
            )));
        }
        if grid.vertical.len() < 2 || grid.nx < 3 || grid.ny < 3 {
            return Err(GenError::Route(
                "the routing grid needs two layers and three tracks each way".into(),
            ));
        }
        Ok(Self {
            grid,
            opts,
            hard: vec![0; n],
            soft: vec![0; n],
            count: vec![0; n],
            owner: vec![0; n],
            history: vec![0.0; n],
            dist: vec![0.0; n],
            prev: vec![0; n],
            seen: vec![0; n],
            mark: vec![0; n],
            search: 0,
            marker: 0,
            expansions: 0,
        })
    }

    /// The grid.
    pub fn grid(&self) -> &RouteGrid {
        &self.grid
    }

    /// Gives a node to a net for good: no other net may use it or its track neighbours.
    pub fn claim(&mut self, layer: u32, ix: u32, iy: u32, net: u32) -> Result<(), GenError> {
        let id = self.grid.id(layer, ix, iy) as usize;
        if self.hard[id] != 0 && self.hard[id] != net + 1 {
            return Err(GenError::Internal(format!(
                "node ({layer},{ix},{iy}) is claimed twice"
            )));
        }
        self.hard[id] = net + 1;
        Ok(())
    }

    /// Whether `net` may take a node as its own before routing: nobody else owns it, it is
    /// not closed, and its neighbours along the track are not another net's.
    pub fn open_to(&self, layer: u32, ix: u32, iy: u32, net: u32) -> bool {
        let id = self.grid.id(layer, ix, iy);
        let mine = |n: u32| {
            let h = self.hard[n as usize];
            h == 0 || h == net + 1
        };
        mine(id)
            && self
                .grid
                .along(id)
                .all(|n| mine(n) || self.hard[n as usize] >= CLOSED_TRACK_NODE)
    }

    /// Closes a node to every net, unless a net owns it already. As with a claimed node,
    /// its track neighbours are closed to the nets that do not own them.
    pub fn block(&mut self, layer: u32, ix: u32, iy: u32) {
        let id = self.grid.id(layer, ix, iy) as usize;
        if self.hard[id] == 0 {
            self.hard[id] = u32::MAX;
        }
    }

    /// Closes one node where artwork crosses the track with room to the next node.
    pub(crate) fn close_node(&mut self, layer: u32, ix: u32, iy: u32) {
        let id = self.grid.id(layer, ix, iy) as usize;
        if self.hard[id] == 0 {
            self.hard[id] = CLOSED_TRACK_NODE;
        }
    }

    fn blocked(&self, node: u32, net: u32) -> bool {
        let foreign = |n: u32| {
            let h = self.hard[n as usize];
            h != 0 && h != net + 1
        };
        foreign(node)
            || self
                .grid
                .along(node)
                .any(|n| self.hard[n as usize] != CLOSED_TRACK_NODE && foreign(n))
    }

    /// Cost factor of putting `net` on `node`, or `None` if the node is not available.
    fn factor(&self, node: u32, net: u32, present: f32) -> Option<f32> {
        if self.blocked(node, net) {
            return None;
        }
        let mut others = self.count[node as usize] as f32;
        for n in self.grid.along(node) {
            others += self.count[n as usize] as f32;
        }
        let mut f = (1.0 + self.history[node as usize]) * (1.0 + present * others);
        let s = self.soft[node as usize];
        if s != 0 && s != net + 1 {
            f += PIN_PENALTY;
        }
        Some(f)
    }

    /// Shortest path from any source to any target inside a window. Returns the nodes from
    /// the source to the target.
    fn find(
        &mut self,
        net: u32,
        sources: &[(u32, f32)],
        targets: &[u32],
        window: Window,
        present: f32,
    ) -> Result<Option<Vec<u32>>, GenError> {
        self.search += 1;
        let (wx0, wy0, wx1, wy1) = window;
        let layers = self.opts.layers.min(self.grid.vertical.len() as u32);
        // Bounding box of the targets, for the estimate of the remaining cost.
        let (mut tx0, mut ty0, mut tx1, mut ty1) = (u32::MAX, u32::MAX, 0, 0);
        for &t in targets {
            let (_, ix, iy) = self.grid.split(t);
            (tx0, ty0, tx1, ty1) = (tx0.min(ix), ty0.min(iy), tx1.max(ix), ty1.max(iy));
        }
        let estimate = |ix: u32, iy: u32| -> f32 {
            let dx = if ix < tx0 {
                tx0 - ix
            } else {
                ix.saturating_sub(tx1)
            };
            let dy = if iy < ty0 {
                ty0 - iy
            } else {
                iy.saturating_sub(ty1)
            };
            (dx + dy) as f32
        };
        let mut heap = BinaryHeap::new();
        for &(node, cost) in sources {
            let (_, ix, iy) = self.grid.split(node);
            let n = node as usize;
            if self.seen[n] == self.search && self.dist[n] <= cost {
                continue;
            }
            self.seen[n] = self.search;
            self.dist[n] = cost;
            self.prev[n] = u32::MAX;
            heap.push(Entry {
                f: cost + estimate(ix, iy),
                g: cost,
                node,
            });
        }
        while let Some(Entry { g, node, .. }) = heap.pop() {
            if g > self.dist[node as usize] {
                continue;
            }
            if targets.binary_search(&node).is_ok() {
                let mut path = vec![node];
                let mut at = node;
                while self.prev[at as usize] != u32::MAX {
                    at = self.prev[at as usize];
                    path.push(at);
                }
                path.reverse();
                return Ok(Some(path));
            }
            self.expansions += 1;
            if self.expansions > self.opts.max_expansions {
                return Err(GenError::Route(format!(
                    "the expansion budget of {} is used up",
                    self.opts.max_expansions
                )));
            }
            let (layer, ix, iy) = self.grid.split(node);
            let mut next = [(u32::MAX, 0.0f32); 4];
            if self.grid.vertical[layer as usize] {
                if iy > wy0 {
                    next[0] = (node - self.grid.nx, 1.0);
                }
                if iy < wy1 {
                    next[1] = (node + self.grid.nx, 1.0);
                }
            } else {
                if ix > wx0 {
                    next[0] = (node - 1, 1.0);
                }
                if ix < wx1 {
                    next[1] = (node + 1, 1.0);
                }
            }
            let plane = self.grid.nx * self.grid.ny;
            let inside = ix >= wx0 && ix <= wx1 && iy >= wy0 && iy <= wy1;
            if inside && layer > 0 {
                next[2] = (node - plane, self.opts.via_cost);
            }
            if inside && layer + 1 < layers {
                next[3] = (node + plane, self.opts.via_cost);
            }
            for (m, edge) in next {
                if m == u32::MAX {
                    continue;
                }
                let Some(factor) = self.factor(m, net, present) else {
                    continue;
                };
                let cost = g + edge * factor;
                let mi = m as usize;
                if self.seen[mi] == self.search && self.dist[mi] <= cost {
                    continue;
                }
                self.seen[mi] = self.search;
                self.dist[mi] = cost;
                self.prev[mi] = node;
                let (_, mx, my) = self.grid.split(m);
                heap.push(Entry {
                    f: cost + estimate(mx, my),
                    g: cost,
                    node: m,
                });
            }
        }
        Ok(None)
    }

    /// The order in which the terminals join the tree: nearest to what is connected first.
    fn order(task: &NetTask, start: Option<(u32, u32)>) -> Vec<usize> {
        let at: Vec<(i64, i64)> = task
            .terminals
            .iter()
            .map(|t| (t.candidates[0].ix as i64, t.candidates[0].iy as i64))
            .collect();
        let n = at.len();
        let mut best = vec![i64::MAX; n];
        let mut done = vec![false; n];
        let mut out = Vec::with_capacity(n);
        let mut last = match start {
            Some((x, y)) => (x as i64, y as i64),
            None => {
                done[0] = true;
                out.push(0);
                at[0]
            }
        };
        while out.len() < n {
            let mut pick = usize::MAX;
            for i in 0..n {
                if done[i] {
                    continue;
                }
                let d = (at[i].0 - last.0).abs() + (at[i].1 - last.1).abs();
                best[i] = best[i].min(d);
                if pick == usize::MAX || best[i] < best[pick] {
                    pick = i;
                }
            }
            done[pick] = true;
            out.push(pick);
            last = at[pick];
        }
        out
    }

    /// `widen` enlarges the first search window: a net that keeps losing its tracks may
    /// have to leave the neighbourhood of its pins.
    fn route_net(
        &mut self,
        task: &NetTask,
        present: f32,
        widen: u32,
    ) -> Result<NetRoute, GenError> {
        self.marker += 1;
        let (nx, ny) = (self.grid.nx, self.grid.ny);
        let mut tree: Vec<u32> = Vec::new();
        let mut vias: Vec<u32> = Vec::new();
        for &(l, ix, iy) in &task.fixed {
            let id = self.grid.id(l, ix, iy);
            self.mark[id as usize] = self.marker;
            tree.push(id);
        }
        for t in &task.terminals {
            if t.candidates.is_empty() {
                return Err(GenError::Route(format!(
                    "net {}: pin {} cannot be reached from the routing grid",
                    task.name, t.name
                )));
            }
        }
        let order = Self::order(task, task.fixed.last().map(|f| (f.1, f.2)));
        let mut access: Vec<Option<Access>> = vec![None; task.terminals.len()];
        let mut first = if tree.is_empty() {
            Some(order[0])
        } else {
            None
        };
        let pending: &[usize] = if first.is_some() {
            &order[1..]
        } else {
            &order[..]
        };
        for &t in pending {
            let terminal = &task.terminals[t];
            let mut targets: Vec<u32> = terminal
                .candidates
                .iter()
                .map(|c| self.grid.id(0, c.ix, c.iy))
                .collect();
            targets.sort_unstable();
            let (mut bx0, mut by0, mut bx1, mut by1) = (u32::MAX, u32::MAX, 0, 0);
            for c in &terminal.candidates {
                (bx0, by0, bx1, by1) = (bx0.min(c.ix), by0.min(c.iy), bx1.max(c.ix), by1.max(c.iy));
            }
            // The window also holds the part of the tree nearest to the pin.
            let (cx, cy) = ((bx0 + bx1) / 2, (by0 + by1) / 2);
            let near = |ix: u32, iy: u32| ix.abs_diff(cx) + iy.abs_diff(cy);
            if let Some(f) = first {
                for c in &task.terminals[f].candidates {
                    (bx0, by0, bx1, by1) =
                        (bx0.min(c.ix), by0.min(c.iy), bx1.max(c.ix), by1.max(c.iy));
                }
            } else {
                let mut best = (u32::MAX, 0, 0);
                for &n in &tree {
                    let (_, ix, iy) = self.grid.split(n);
                    if near(ix, iy) < best.0 {
                        best = (near(ix, iy), ix, iy);
                    }
                }
                (bx0, by0, bx1, by1) = (
                    bx0.min(best.1),
                    by0.min(best.2),
                    bx1.max(best.1),
                    by1.max(best.2),
                );
            }
            let mut path = None;
            for attempt in 0..=WINDOWS.len() {
                let window: Window = match WINDOWS.get(attempt) {
                    Some(&m) => {
                        let m = m + widen;
                        (
                            bx0.saturating_sub(m).max(1),
                            by0.saturating_sub(m).max(1),
                            (bx1 + m).min(nx - 2),
                            (by1 + m).min(ny - 2),
                        )
                    }
                    None => (1, 1, nx - 2, ny - 2),
                };
                let mut sources: Vec<(u32, f32)> = Vec::new();
                if let Some(f) = first {
                    for c in &task.terminals[f].candidates {
                        let id = self.grid.id(0, c.ix, c.iy);
                        if let Some(factor) = self.factor(id, task.net, present) {
                            sources.push((id, c.cost + factor));
                        }
                    }
                } else {
                    for &n in &tree {
                        let (_, ix, iy) = self.grid.split(n);
                        // A port stub starts on the macro edge, outside the window.
                        if (ix >= window.0
                            && ix <= window.2
                            && iy + 1 >= window.1
                            && iy <= window.3)
                            || attempt == WINDOWS.len()
                        {
                            sources.push((n, 0.0));
                        }
                    }
                }
                if sources.is_empty() {
                    continue;
                }
                path = self.find(task.net, &sources, &targets, window, present)?;
                if path.is_some() {
                    break;
                }
            }
            let Some(path) = path else {
                if std::env::var_os("RUSTSRAM_ROUTE_TRACE").is_some() {
                    eprintln!(
                        "route: {} -> {} from {:?} to {:?}",
                        task.name,
                        terminal.name,
                        if let Some(f) = first {
                            task.terminals[f]
                                .candidates
                                .iter()
                                .map(|c| self.grid.id(0, c.ix, c.iy))
                                .collect()
                        } else {
                            tree.clone()
                        }
                        .iter()
                        .map(|&id| (self.grid.split(id), self.blocked(id, task.net)))
                        .collect::<Vec<_>>(),
                        targets
                            .iter()
                            .map(|&id| (self.grid.split(id), self.blocked(id, task.net)))
                            .collect::<Vec<_>>(),
                    );
                }
                return Err(GenError::Route(format!(
                    "net {}: no path to pin {}",
                    task.name, terminal.name
                )));
            };
            let pick = |node: u32, t: usize, grid: &RouteGrid| -> Option<Access> {
                let (_, ix, iy) = grid.split(node);
                task.terminals[t]
                    .candidates
                    .iter()
                    .copied()
                    .find(|c| c.ix == ix && c.iy == iy)
            };
            if let Some(f) = first.take() {
                access[f] = pick(path[0], f, &self.grid);
            }
            access[t] = pick(*path.last().expect("a path has a node"), t, &self.grid);
            let plane = nx * ny;
            for pair in path.windows(2) {
                let (a, b) = (pair[0].min(pair[1]), pair[0].max(pair[1]));
                if b - a == plane {
                    vias.push(a);
                }
            }
            for n in path {
                if self.mark[n as usize] != self.marker {
                    self.mark[n as usize] = self.marker;
                    tree.push(n);
                }
            }
        }
        let mut chosen = Vec::with_capacity(access.len());
        for (a, t) in access.into_iter().zip(&task.terminals) {
            chosen.push(a.ok_or_else(|| {
                GenError::Internal(format!(
                    "net {}: pin {} was not connected",
                    task.name, t.name
                ))
            })?);
        }
        tree.sort_unstable();
        vias.sort_unstable();
        vias.dedup();
        Ok(NetRoute {
            net: task.net,
            nodes: tree,
            vias,
            access: chosen,
        })
    }

    fn occupy(&mut self, route: &NetRoute, add: bool) {
        for &n in &route.nodes {
            let n = n as usize;
            if add {
                self.count[n] += 1;
            } else {
                self.count[n] -= 1;
            }
            self.owner[n] ^= route.net + 1;
        }
    }

    /// Whether a routed net shares a node with another net or touches one along a track;
    /// the nodes in conflict get more expensive.
    fn in_conflict(&mut self, route: &NetRoute) -> bool {
        let mut bad = false;
        for &n in &route.nodes {
            let mut clash = self.count[n as usize] > 1;
            for m in self.grid.along(n) {
                let c = self.count[m as usize];
                if c > 1 || (c == 1 && self.owner[m as usize] != route.net + 1) {
                    clash = true;
                }
            }
            if clash {
                self.history[n as usize] += HISTORY_STEP;
                bad = true;
            }
        }
        bad
    }

    /// Routes all nets. Tasks whose net has fewer than two connection points are returned
    /// with their fixed nodes only.
    pub fn route(&mut self, tasks: &[NetTask]) -> Result<(Vec<NetRoute>, RouteStats), GenError> {
        for task in tasks {
            for t in &task.terminals {
                for c in &t.candidates {
                    let id = self.grid.id(0, c.ix, c.iy) as usize;
                    self.soft[id] = if self.soft[id] == 0 || self.soft[id] == task.net + 1 {
                        task.net + 1
                    } else {
                        u32::MAX
                    };
                }
            }
            for &(l, ix, iy) in &task.fixed {
                self.claim(l, ix, iy, task.net)?;
            }
        }
        // Short nets first: they have the least freedom.
        let span = |t: &NetTask| -> u32 {
            let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
            let points = t
                .terminals
                .iter()
                .filter_map(|t| t.candidates.first())
                .map(|c| (c.ix, c.iy))
                .chain(t.fixed.iter().map(|f| (f.1, f.2)));
            for (x, y) in points {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            }
            if x0 == u32::MAX {
                0
            } else {
                (x1 - x0) + (y1 - y0)
            }
        };
        let mut order: Vec<usize> = (0..tasks.len()).collect();
        order.sort_by_key(|&i| (span(&tasks[i]), i));
        let mut routes: Vec<NetRoute> = vec![NetRoute::default(); tasks.len()];
        let mut present = PRESENT_START;
        for &i in &order {
            routes[i] = self.route_net(&tasks[i], present, 0)?;
            let r = std::mem::take(&mut routes[i]);
            self.occupy(&r, true);
            routes[i] = r;
        }
        let mut reroutes = vec![0u32; tasks.len()];
        let mut iterations = 0;
        let mut least_conflicts = tasks.len();
        let mut last_improvement = 0;
        // For studying convergence: the number of nets in conflict after every round.
        let trace = std::env::var_os("RUSTSRAM_ROUTE_TRACE").is_some();
        loop {
            let mut bad = Vec::new();
            for &i in &order {
                let r = std::mem::take(&mut routes[i]);
                if self.in_conflict(&r) {
                    bad.push(i);
                }
                routes[i] = r;
            }
            if bad.is_empty() {
                break;
            }
            if trace {
                eprintln!(
                    "route: round {iterations}: {} of {} nets in conflict",
                    bad.len(),
                    tasks.len()
                );
            }
            if bad.len() < least_conflicts {
                least_conflicts = bad.len();
                last_improvement = iterations;
            }
            // Retry on a roomier grid if congestion stays high and negotiation stalls.
            let hopeless = iterations - last_improvement >= 30 && bad.len() * 4 > tasks.len();
            if iterations == self.opts.max_iterations || hopeless {
                // Name the first few nets with the nodes they fight over and their rivals.
                let name_of: std::collections::BTreeMap<u32, &str> =
                    tasks.iter().map(|t| (t.net, t.name.as_str())).collect();
                let mut holders: std::collections::BTreeMap<u32, Vec<u32>> =
                    std::collections::BTreeMap::new();
                for r in &routes {
                    for &n in &r.nodes {
                        holders.entry(n).or_default().push(r.net);
                    }
                }
                let mut detail = Vec::new();
                for &i in bad.iter().take(6) {
                    let r = &routes[i];
                    let mut clashes = Vec::new();
                    for &n in &r.nodes {
                        let mut rivals: Vec<u32> = Vec::new();
                        for m in std::iter::once(n).chain(self.grid.along(n)) {
                            rivals.extend(
                                holders
                                    .get(&m)
                                    .into_iter()
                                    .flatten()
                                    .filter(|&&o| o != r.net),
                            );
                        }
                        rivals.sort_unstable();
                        rivals.dedup();
                        if !rivals.is_empty() && clashes.len() < 3 {
                            let (l, ix, iy) = self.grid.split(n);
                            let names: Vec<&str> = rivals
                                .iter()
                                .map(|o| name_of.get(o).copied().unwrap_or("?"))
                                .collect();
                            clashes.push(format!(
                                "layer {l} track ({ix},{iy}) with {}",
                                names.join("/")
                            ));
                        }
                    }
                    detail.push(format!("{}: {}", tasks[i].name, clashes.join("; ")));
                }
                // For debugging a failed run: every route, one net per line.
                if let Some(path) = std::env::var_os("RUSTSRAM_ROUTE_DUMP") {
                    let mut text = String::new();
                    for (task, r) in tasks.iter().zip(&routes) {
                        let nodes: Vec<String> = r
                            .nodes
                            .iter()
                            .map(|&n| {
                                let (l, ix, iy) = self.grid.split(n);
                                format!("{l}:{ix}:{iy}")
                            })
                            .collect();
                        text.push_str(&format!(
                            "{} {} {}\n",
                            task.name,
                            if bad.contains(
                                &tasks
                                    .iter()
                                    .position(|t| t.net == task.net)
                                    .unwrap_or(usize::MAX)
                            ) {
                                "BAD"
                            } else {
                                "ok"
                            },
                            nodes.join(" ")
                        ));
                    }
                    let _ = std::fs::write(path, text);
                }
                return Err(GenError::Route(format!(
                    "{} nets still share tracks after {iterations} rounds of negotiation. {}",
                    bad.len(),
                    detail.join(" | ")
                )));
            }
            iterations += 1;
            present = (present * PRESENT_GROWTH).min(PRESENT_MAX);
            for &i in &bad {
                let old = std::mem::take(&mut routes[i]);
                self.occupy(&old, false);
                reroutes[i] += 1;
                let new = self.route_net(&tasks[i], present, WIDEN_STEP * reroutes[i])?;
                self.occupy(&new, true);
                routes[i] = new;
            }
        }
        let stats = RouteStats {
            nets: tasks.len(),
            iterations,
            expansions: self.expansions,
            nodes: routes.iter().map(|r| r.nodes.len()).sum(),
            vias: routes.iter().map(|r| r.vias.len()).sum(),
            layers: self.opts.layers.min(self.grid.vertical.len() as u32),
        };
        Ok((routes, stats))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pin(name: &str, ix: u32, iy: u32) -> Terminal {
        Terminal {
            name: name.into(),
            candidates: vec![Access {
                direct: false,
                ix,
                iy,
                patch: None,
                dx: 0,
                dy: 0,
                cost: 0.0,
            }],
        }
    }

    fn grid() -> RouteGrid {
        RouteGrid {
            nx: 24,
            ny: 24,
            vertical: vec![true, false, true],
            guard: vec![1; 3],
        }
    }

    /// No two nets on one node, and none on track neighbours.
    fn assert_legal(grid: &RouteGrid, routes: &[NetRoute]) {
        let mut owner = vec![0u32; grid.nodes()];
        for r in routes {
            for &n in &r.nodes {
                assert_eq!(owner[n as usize], 0, "node {n} is used twice");
                owner[n as usize] = r.net + 1;
            }
        }
        for r in routes {
            for &n in &r.nodes {
                for m in grid.along(n) {
                    let o = owner[m as usize];
                    assert!(
                        o == 0 || o == r.net + 1,
                        "nets {} and {} touch along a track",
                        r.net,
                        o - 1
                    );
                }
            }
        }
    }

    #[test]
    fn crossing_nets_end_on_different_layers() {
        let mut router = Router::new(grid(), RouteOptions::default()).unwrap();
        let tasks = vec![
            NetTask {
                net: 0,
                name: "a".into(),
                terminals: vec![pin("a0", 4, 10), pin("a1", 18, 10)],
                fixed: vec![],
            },
            NetTask {
                net: 1,
                name: "b".into(),
                terminals: vec![pin("b0", 10, 4), pin("b1", 10, 18)],
                fixed: vec![],
            },
        ];
        let (routes, stats) = router.route(&tasks).unwrap();
        assert_legal(router.grid(), &routes);
        assert_eq!(stats.nets, 2);
        // Each pin is reached on the lowest layer.
        for (task, route) in tasks.iter().zip(&routes) {
            for t in &task.terminals {
                let c = t.candidates[0];
                assert!(
                    route
                        .nodes
                        .binary_search(&router.grid().id(0, c.ix, c.iy))
                        .is_ok()
                );
            }
        }
    }

    #[test]
    fn many_parallel_nets_negotiate_their_tracks() {
        let mut router = Router::new(grid(), RouteOptions::default()).unwrap();
        // Eight nets all want to cross the same few rows.
        let tasks: Vec<NetTask> = (0..8)
            .map(|i| NetTask {
                net: i,
                name: format!("n{i}"),
                terminals: vec![pin("l", 2, 4 + 2 * i), pin("r", 20, 18 - 2 * i)],
                fixed: vec![],
            })
            .collect();
        let (routes, _) = router.route(&tasks).unwrap();
        assert_legal(router.grid(), &routes);
    }

    #[test]
    fn a_port_stub_is_the_start_of_its_net() {
        let mut router = Router::new(grid(), RouteOptions::default()).unwrap();
        let tasks = vec![NetTask {
            net: 3,
            name: "p".into(),
            terminals: vec![pin("d", 12, 15)],
            fixed: vec![(0, 6, 0), (0, 6, 1)],
        }];
        let (routes, _) = router.route(&tasks).unwrap();
        let g = router.grid();
        assert!(
            routes[0].nodes.contains(&g.id(0, 6, 0)) && routes[0].nodes.contains(&g.id(0, 12, 15))
        );
        assert!(!routes[0].vias.is_empty());
    }

    #[test]
    fn a_pin_without_access_is_reported_by_name() {
        let mut router = Router::new(grid(), RouteOptions::default()).unwrap();
        let tasks = vec![NetTask {
            net: 0,
            name: "x".into(),
            terminals: vec![
                pin("ok", 3, 3),
                Terminal {
                    name: "u_cell/A".into(),
                    candidates: vec![],
                },
            ],
            fixed: vec![],
        }];
        let err = router.route(&tasks).unwrap_err().to_string();
        assert!(err.contains("u_cell/A"), "{err}");
    }

    #[test]
    fn the_node_budget_is_checked_before_allocation() {
        let big = RouteGrid {
            nx: 10_000,
            ny: 10_000,
            vertical: vec![true, false, true],
            guard: vec![1; 3],
        };
        assert!(Router::new(big, RouteOptions::default()).is_err());
    }
}
