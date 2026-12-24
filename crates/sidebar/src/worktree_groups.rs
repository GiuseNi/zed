use chrono::{DateTime, Utc};
use git::repository::Worktree;
use gpui::SharedString;
use itertools::Itertools as _;
use remote::RemoteConnectionOptions;
use std::cmp::Reverse;
use std::collections::HashSet;
use std::path::Path;
use ui::AgentThreadStatus;
use util::path_list::PathList;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct WorktreeKey {
    pub(crate) host: Option<RemoteConnectionOptions>,
    pub(crate) folder_paths: PathList,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WorktreeBranch {
    Named(SharedString),
    Detached,
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct StatusCounts {
    pub(crate) waiting: usize,
    pub(crate) errors: usize,
    pub(crate) finished: usize,
    pub(crate) running: usize,
}

impl StatusCounts {
    pub(crate) fn record(&mut self, status: AgentThreadStatus, is_notified: bool) {
        match status {
            AgentThreadStatus::WaitingForConfirmation => self.waiting += 1,
            AgentThreadStatus::Error => self.errors += 1,
            AgentThreadStatus::Running => self.running += 1,
            AgentThreadStatus::Completed | AgentThreadStatus::Unconfirmed => {}
        }
        if is_notified {
            self.finished += 1;
        }
    }
}

pub(crate) struct WorktreeRows<T> {
    pub(crate) folder_paths: PathList,
    pub(crate) rows: Vec<T>,
}

pub(crate) fn known_worktrees(
    main_paths: &PathList,
    open_folder_paths: &[PathList],
    linked_worktrees: &[Worktree],
    reported_worktrees: &[Worktree],
) -> Vec<PathList> {
    let bare_paths = reported_worktrees
        .iter()
        .filter(|worktree| worktree.is_bare)
        .map(|worktree| worktree.path.as_path())
        .collect::<HashSet<&Path>>();
    let linked_folder_paths = linked_worktrees
        .iter()
        .map(|worktree| PathList::new(std::slice::from_ref(&worktree.path)));
    std::iter::once(main_paths.clone())
        .chain(open_folder_paths.iter().cloned())
        .chain(linked_folder_paths)
        .filter(|folder_paths| {
            !folder_paths.paths().is_empty()
                && !folder_paths
                    .paths()
                    .iter()
                    .any(|path| bare_paths.contains(path.as_path()))
        })
        .unique()
        .collect()
}

pub(crate) fn group_by_worktree<T>(
    rows: Vec<T>,
    known_worktrees: &[PathList],
    main_paths: &PathList,
    folder_paths: impl Fn(&T) -> &PathList,
    activity: impl Fn(&T) -> DateTime<Utc>,
) -> Vec<WorktreeRows<T>> {
    let mut groups: Vec<WorktreeRows<T>> = Vec::new();
    for worktree in known_worktrees {
        if !groups.iter().any(|group| group.folder_paths == *worktree) {
            groups.push(WorktreeRows {
                folder_paths: worktree.clone(),
                rows: Vec::new(),
            });
        }
    }

    for row in rows {
        let worktree = folder_paths(&row).clone();
        match groups
            .iter_mut()
            .find(|group| group.folder_paths == worktree)
        {
            Some(group) => group.rows.push(row),
            None => groups.push(WorktreeRows {
                folder_paths: worktree,
                rows: vec![row],
            }),
        }
    }

    groups.sort_by_cached_key(|group| {
        let latest_activity = group.rows.iter().map(&activity).max();
        let rank = if group.folder_paths == *main_paths {
            0
        } else if latest_activity.is_some() {
            1
        } else {
            2
        };
        let empty_folder_name = if latest_activity.is_none() {
            group
                .folder_paths
                .ordered_paths()
                .next()
                .and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy().to_lowercase())
        } else {
            None
        };
        (
            rank,
            Reverse(latest_activity),
            empty_folder_name,
            group.folder_paths.paths_owned(),
        )
    });
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use remote::MockConnectionOptions;

    fn paths(path: &str) -> PathList {
        PathList::new(&[path])
    }

    fn row_paths(row: &(PathList, i64)) -> &PathList {
        &row.0
    }

    fn row_activity(row: &(PathList, i64)) -> DateTime<Utc> {
        DateTime::from_timestamp(row.1, 0).expect("test timestamp is in range")
    }

    fn group(
        rows: Vec<(PathList, i64)>,
        known_worktrees: &[PathList],
    ) -> Vec<WorktreeRows<(PathList, i64)>> {
        group_by_worktree(
            rows,
            known_worktrees,
            &paths("/zed"),
            row_paths,
            row_activity,
        )
    }

    fn group_paths(groups: &[WorktreeRows<(PathList, i64)>]) -> Vec<PathList> {
        groups
            .iter()
            .map(|group| group.folder_paths.clone())
            .collect()
    }

    #[test]
    fn groups_main_first_then_recent_then_empty() {
        let groups = group(
            vec![
                (paths("/wt/old"), 1),
                (paths("/wt/new"), 9),
                (paths("/zed"), 0),
            ],
            &[
                paths("/zed"),
                paths("/wt/zeta"),
                paths("/wt/Alfa"),
                paths("/wt/new"),
            ],
        );

        assert_eq!(
            group_paths(&groups),
            vec![
                paths("/zed"),
                paths("/wt/new"),
                paths("/wt/old"),
                paths("/wt/Alfa"),
                paths("/wt/zeta"),
            ]
        );
    }

    #[test]
    fn keeps_empty_main_first() {
        let groups = group(vec![(paths("/wt/a"), 5)], &[paths("/zed")]);

        assert_eq!(group_paths(&groups), vec![paths("/zed"), paths("/wt/a")]);
        assert_eq!(groups.first().map(|group| group.rows.len()), Some(0));
    }

    #[test]
    fn omits_main_when_unknown_and_empty() {
        let groups = group(vec![(paths("/wt/a"), 5)], &[]);

        assert_eq!(group_paths(&groups), vec![paths("/wt/a")]);
    }

    #[test]
    fn empty_groups_sort_by_name_ignoring_case_and_path() {
        let groups = group_by_worktree(
            Vec::new(),
            &[
                paths("/main"),
                paths("/a/zeta"),
                paths("/b/Yota"),
                paths("/c/alfa"),
            ],
            &paths("/main"),
            row_paths,
            row_activity,
        );

        assert_eq!(
            group_paths(&groups),
            vec![
                paths("/main"),
                paths("/c/alfa"),
                paths("/b/Yota"),
                paths("/a/zeta"),
            ]
        );
    }

    #[test]
    fn status_counts_keep_every_state() {
        let mut counts = StatusCounts::default();
        counts.record(AgentThreadStatus::Running, false);
        counts.record(AgentThreadStatus::WaitingForConfirmation, false);
        counts.record(AgentThreadStatus::Error, false);
        counts.record(AgentThreadStatus::Completed, true);

        assert_eq!(
            counts,
            StatusCounts {
                waiting: 1,
                errors: 1,
                finished: 1,
                running: 1,
            }
        );
    }

    fn worktree(path: &str, is_bare: bool) -> Worktree {
        Worktree {
            path: path.into(),
            ref_name: None,
            sha: "aaa".into(),
            is_main: false,
            is_bare,
        }
    }

    #[test]
    fn test_bare_repository_is_not_listed_as_worktree() {
        let linked_worktrees = [worktree("/bare", true), worktree("/wt/alfa", false)];
        assert_eq!(
            known_worktrees(
                &paths("/project"),
                &[paths("/project"), paths("/bare")],
                &linked_worktrees,
                &linked_worktrees,
            ),
            vec![paths("/project"), paths("/wt/alfa")]
        );

        // A bare main folder is only reported by repositories of the other worktrees.
        assert_eq!(
            known_worktrees(
                &paths("/project"),
                &[paths("/wt/alfa"), PathList::new(&["/project", "/other"])],
                &[worktree("/wt/beta", false)],
                &[worktree("/project", true), worktree("/wt/beta", false)],
            ),
            vec![paths("/wt/alfa"), paths("/wt/beta")]
        );
    }

    #[test]
    fn worktree_key_distinguishes_hosts() {
        let local = WorktreeKey {
            host: None,
            folder_paths: paths("/zed"),
        };
        let remote = WorktreeKey {
            host: Some(RemoteConnectionOptions::Mock(MockConnectionOptions {
                id: 1,
            })),
            folder_paths: paths("/zed"),
        };

        assert_ne!(local, remote);
    }
}
