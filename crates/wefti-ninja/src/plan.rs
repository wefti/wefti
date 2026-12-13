// SPDX-License-Identifier: MIT OR Apache-2.0

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet, VecDeque};

use wefti_host::Host;

use crate::dirty::{Dep, Inputs, Logs, Scan, discover};
use crate::graph::{EdgeId, Manifest, NodeId};
use crate::{NinjaError, invalid};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Done {
    Success,
    Failed,
}

pub(crate) struct Task {
    pub(crate) remaining: usize,
    pub(crate) dependents: Vec<(usize, EdgeId)>,
    pub(crate) blocked: bool,
    pub(crate) inputs: Inputs,
    pub(crate) deps: Vec<(EdgeId, usize)>,
    pub(crate) predecessors: Vec<EdgeId>,
    pub(crate) dyndep: Option<NodeId>,
    pub(crate) hash: Option<u64>,
    pub(crate) settled: bool,
    priority: Priority,
    pool: Option<usize>,
}

impl Task {
    fn settles(&self) -> bool {
        self.settled && !self.blocked
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Priority {
    weight: usize,
    id: Reverse<EdgeId>,
}

#[derive(Default)]
struct Pool {
    depth: usize,
    scheduled: usize,
    delayed: BinaryHeap<Priority>,
}

#[derive(Default)]
pub(crate) struct Plan {
    pub(crate) tasks: BTreeMap<EdgeId, Task>,
    ready: BinaryHeap<Priority>,
    pools: Vec<Pool>,
    settled: Vec<EdgeId>,
    pub(crate) ordered: Vec<EdgeId>,
    pub(crate) validations: Vec<NodeId>,
}

struct Frame {
    id: EdgeId,
    next: usize,
}

impl Plan {
    pub(crate) fn create(
        host: &dyn Host,
        graph: &Manifest,
        roots: &[NodeId],
        logs: &Logs,
        scan: &mut Scan,
        done: &HashMap<EdgeId, Done>,
        loaded: &HashSet<NodeId>,
    ) -> Result<Self, NinjaError> {
        let mut plan = Self {
            pools: graph
                .pools
                .iter()
                .map(|pool| Pool {
                    depth: pool.depth,
                    ..Pool::default()
                })
                .collect(),
            ..Self::default()
        };
        let mut roots = VecDeque::from(roots.to_vec());
        let mut visits = HashSet::new();
        let mut discovered_size = 0usize;
        let mut logged = Vec::new();
        while let Some(node) = roots.pop_front() {
            let Some(id) = graph.producer(node) else {
                let path = graph.path(node);
                if scan.time(host, graph, node)?.is_none() {
                    return Err(invalid(format!(
                        "'{path}' is missing and no rule can build it"
                    )));
                }
                continue;
            };
            if done.contains_key(&id) || plan.tasks.contains_key(&id) {
                continue;
            }
            let link = |node: NodeId| {
                let producer = graph.producer(node)?;
                let output = graph
                    .edges
                    .get(producer)?
                    .outputs()
                    .position(|output| output == node)
                    .unwrap_or(0);
                Some((producer, output))
            };
            let mut stack = Vec::new();
            let mut push = |plan: &mut Plan,
                            stack: &mut Vec<Frame>,
                            roots: &mut VecDeque<NodeId>,
                            id: EdgeId| {
                let edge = graph
                    .edges
                    .get(id)
                    .ok_or_else(|| invalid("Unknown scheduled edge"))?;
                roots.extend(&edge.validations);
                plan.validations.extend(&edge.validations);
                let dyndep = edge.dyndep.filter(|node| !loaded.contains(node));
                let mut deps = Vec::new();
                let mut inputs = Inputs {
                    discovered: Vec::new(),
                    incomplete: false,
                };
                if let Some(file) = dyndep {
                    deps.extend(link(file));
                } else {
                    if edge.rule.is_some() {
                        inputs = discover(host, graph, edge, logs, scan, &mut logged)?;
                        discovered_size = discovered_size
                            .saturating_add(inputs.discovered.len() * std::mem::size_of::<Dep>());
                        if discovered_size.saturating_add(scan.extra_bytes) > 64 * 1024 * 1024 {
                            return Err(invalid(
                                "Discovered Ninja dependencies exceed the size limit",
                            ));
                        }
                    }
                    deps.extend(
                        edge.inputs()
                            .chain(edge.order_only.iter().copied())
                            .filter_map(link),
                    );
                    deps.extend(inputs.discovered.iter().filter_map(|&dep| match dep {
                        Dep::Node(node) => link(node),
                        Dep::Extra(_) => None,
                    }));
                }
                deps.sort_unstable();
                deps.dedup_by_key(|&mut (dep, _)| dep);
                let blocked = deps
                    .iter()
                    .any(|(dep, _)| done.get(dep) == Some(&Done::Failed));
                let predecessors = deps.iter().map(|&(dep, _)| dep).collect();
                deps.retain(|(dep, _)| !done.contains_key(dep));
                plan.tasks.insert(
                    id,
                    Task {
                        remaining: deps.len(),
                        deps,
                        predecessors,
                        blocked,
                        inputs,
                        dyndep,
                        dependents: Vec::new(),
                        hash: None,
                        settled: false,
                        priority: Priority {
                            weight: usize::from(edge.rule.is_some()),
                            id: Reverse(id),
                        },
                        pool: edge.pool,
                    },
                );
                stack.push(Frame { id, next: 0 });
                Ok::<(), NinjaError>(())
            };
            push(&mut plan, &mut stack, &mut roots, id)?;
            visits.insert(id);
            while let Some(frame) = stack.last_mut() {
                let task = plan
                    .tasks
                    .get(&frame.id)
                    .ok_or_else(|| invalid("Unknown scheduled task"))?;
                if let Some(&(dep, output)) = task.deps.get(frame.next) {
                    frame.next += 1;
                    if visits.contains(&dep) {
                        let from = graph
                            .edges
                            .get(frame.id)
                            .and_then(|edge| edge.outputs().next())
                            .map_or("", |id| graph.path(id));
                        let to = graph
                            .edges
                            .get(dep)
                            .and_then(|edge| edge.outputs().next())
                            .map_or("", |id| graph.path(id));
                        return Err(invalid(format!("Dependency cycle from '{from}' to '{to}'")));
                    }
                    if let Some(dependency) = plan.tasks.get_mut(&dep) {
                        dependency.dependents.push((output, frame.id));
                    } else {
                        let parent = frame.id;
                        push(&mut plan, &mut stack, &mut roots, dep)?;
                        visits.insert(dep);
                        if let Some(dependency) = plan.tasks.get_mut(&dep) {
                            dependency.dependents.push((output, parent));
                        }
                    }
                } else {
                    let id = frame.id;
                    visits.remove(&id);
                    plan.ordered.push(id);
                    stack.pop();
                }
            }
        }
        let mut weights = vec![0; graph.edges.len()];
        for &id in plan.ordered.iter().rev() {
            let Some(task) = plan.tasks.get(&id) else {
                continue;
            };
            let longest = task
                .dependents
                .iter()
                .filter_map(|&(_, dependent)| weights.get(dependent).copied())
                .max()
                .unwrap_or(0);
            if let Some(weight) = weights.get_mut(id) {
                *weight = task.priority.weight + longest;
            }
        }
        for (&id, task) in &mut plan.tasks {
            task.priority.weight = weights.get(id).copied().unwrap_or(0);
        }
        Ok(plan)
    }

    pub(crate) fn start(&mut self, running: &HashSet<EdgeId>) {
        for (id, task) in &self.tasks {
            if running.contains(id)
                && let Some(state) = task.pool.and_then(|pool| self.pools.get_mut(pool))
            {
                state.scheduled += 1;
            }
        }
        let initial = |plan: &Self, settled: bool| {
            plan.tasks
                .iter()
                .filter(|(id, task)| {
                    task.remaining == 0 && !running.contains(id) && task.settles() == settled
                })
                .map(|(&id, _)| id)
                .collect::<Vec<_>>()
        };
        for id in initial(self, true) {
            self.settled.push(id);
            self.release(id, Done::Success, false);
        }
        let delayed = initial(self, false)
            .into_iter()
            .filter_map(|id| self.enqueue(id))
            .collect::<BTreeSet<_>>();
        for pool in delayed {
            self.retrieve(pool);
        }
    }

    pub(crate) fn take_settled(&mut self) -> Vec<EdgeId> {
        std::mem::take(&mut self.settled)
    }

    pub(crate) fn pop(&mut self) -> Option<EdgeId> {
        self.ready.pop().map(|priority| priority.id.0)
    }

    pub(crate) fn requeue(&mut self, id: EdgeId) {
        if let Some(task) = self.tasks.get(&id) {
            self.ready.push(task.priority);
        }
    }

    pub(crate) fn queued(&self) -> impl Iterator<Item = &Task> {
        self.ready
            .iter()
            .filter_map(|priority| self.tasks.get(&priority.id.0))
    }

    fn enqueue(&mut self, id: EdgeId) -> Option<usize> {
        let task = self.tasks.get(&id)?;
        if let Some(pool) = task.pool
            && let Some(state) = self.pools.get_mut(pool)
            && state.depth != 0
        {
            state.delayed.push(task.priority);
            return Some(pool);
        }
        self.ready.push(task.priority);
        None
    }

    fn schedule(&mut self, id: EdgeId) {
        if let Some(pool) = self.enqueue(id) {
            self.retrieve(pool);
        }
    }

    fn retrieve(&mut self, pool: usize) {
        let Some(state) = self.pools.get_mut(pool) else {
            return;
        };
        while state.scheduled < state.depth {
            let Some(priority) = state.delayed.pop() else {
                break;
            };
            state.scheduled += 1;
            self.ready.push(priority);
        }
    }

    pub(crate) fn finish(&mut self, id: EdgeId, result: Done) {
        if let Some(pool) = self.tasks.get(&id).and_then(|task| task.pool) {
            if let Some(state) = self.pools.get_mut(pool) {
                state.scheduled = state.scheduled.saturating_sub(1);
            }
            self.retrieve(pool);
        }
        self.release(id, result, true);
    }

    fn release(&mut self, id: EdgeId, result: Done, schedule: bool) {
        let mut stack = vec![(self.dependents(id), result == Done::Failed)];
        while let Some((dependents, failed)) = stack.last_mut() {
            let failed = *failed;
            let Some((_, dependent)) = dependents.next() else {
                stack.pop();
                continue;
            };
            let Some(task) = self.tasks.get_mut(&dependent) else {
                continue;
            };
            task.blocked |= failed;
            let Some(remaining) = task.remaining.checked_sub(1) else {
                continue;
            };
            task.remaining = remaining;
            if remaining != 0 {
                continue;
            }
            if task.settles() {
                self.settled.push(dependent);
                stack.push((self.dependents(dependent), false));
            } else if schedule {
                self.schedule(dependent);
            }
        }
    }

    fn dependents(&mut self, id: EdgeId) -> std::vec::IntoIter<(usize, EdgeId)> {
        let mut dependents = self
            .tasks
            .get_mut(&id)
            .map(|task| std::mem::take(&mut task.dependents))
            .unwrap_or_default();
        dependents.sort_unstable();
        dependents.into_iter()
    }
}
