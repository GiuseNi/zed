use chrono::{DateTime, Utc};
use git::repository::Worktree;
use gpui::SharedString;
use itertools::Itertools as _;
use remote::RemoteConnectionOptions;
use std::cmp::Reverse;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use ui::AgentThreadStatus;
use util::path_list::PathList;
use util::paths::PathStyle;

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

/// `git worktree list` prints no `HEAD` for a bare entry and the parser drops it, so a bare
/// repository shows only as a folder that its linked worktrees don't list.
///
/// `linked_repositories` pairs the folder each open linked worktree belongs to with what it lists.
pub(crate) fn bare_main_paths<'a>(
    linked_repositories: impl IntoIterator<Item = (&'a Path, &'a [Worktree])>,
    work_directories: &HashSet<&Path>,
) -> Vec<PathBuf> {
    linked_repositories
        .into_iter()
        .filter(|(main_path, worktrees)| {
            !work_directories.contains(main_path)
                && !worktrees.iter().any(|worktree| worktree.path == *main_path)
        })
        .map(|(main_path, _)| main_path.to_path_buf())
        .collect()
}

/// Whether `folder_path` is where Zed would create a worktree of the repository at `main_path`.
pub(crate) fn is_managed_worktree_path(
    folder_path: &Path,
    main_path: &Path,
    worktree_directory_setting: &str,
) -> bool {
    let Ok(directory) = project::worktrees_directory_for_repo(
        main_path,
        worktree_directory_setting,
        PathStyle::local(),
    ) else {
        return false;
    };
    folder_path.file_name() == main_path.file_name()
        && folder_path
            .parent()
            .is_some_and(|parent| parent != directory && parent.starts_with(&directory))
}

pub(crate) fn known_worktrees(
    main_paths: &PathList,
    open_folder_paths: &[PathList],
    linked_worktrees: &[Worktree],
    reported_worktrees: &[Worktree],
    bare_main_paths: &[PathBuf],
) -> Vec<PathList> {
    let bare_paths = reported_worktrees
        .iter()
        .filter(|worktree| worktree.is_bare)
        .map(|worktree| worktree.path.as_path())
        .chain(bare_main_paths.iter().map(PathBuf::as_path))
        .collect::<HashSet<&Path>>();
    let linked_folder_paths = linked_worktrees
        .iter()
        .map(|worktree| PathList::new(std::slice::from_ref(&worktree.path)));
    // A project holding a repository and its own worktree repeats the main path, which names no
    // checkout of its own.
    let main_worktree = main_paths
        .paths()
        .iter()
        .all_unique()
        .then(|| main_paths.clone());
    main_worktree
        .into_iter()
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
                &[],
            ),
            vec![paths("/project"), paths("/wt/alfa")]
        );

        // `is_bare` applies to the main folder too.
        assert_eq!(
            known_worktrees(
                &paths("/project"),
                &[paths("/wt/alfa"), PathList::new(&["/project", "/other"])],
                &[worktree("/wt/beta", false)],
                &[worktree("/project", true), worktree("/wt/beta", false)],
                &[],
            ),
            vec![paths("/wt/alfa"), paths("/wt/beta")]
        );
    }

    #[test]
    fn bare_main_folder_is_detected_by_its_absence() {
        let normal = [worktree("/project", false), worktree("/wt/beta", false)];
        let bare = [worktree("/wt/beta", false)];
        let lone: [Worktree; 0] = [];
        let work_directories = HashSet::from([Path::new("/wt/alfa"), Path::new("/open")]);
        let absent = bare_main_paths(
            [
                (Path::new("/project"), normal.as_slice()),
                (Path::new("/open"), bare.as_slice()),
                (Path::new("/zed.git"), bare.as_slice()),
                (Path::new("/dotbare"), lone.as_slice()),
            ],
            &work_directories,
        );
        assert_eq!(
            absent,
            vec![PathBuf::from("/zed.git"), PathBuf::from("/dotbare")]
        );

        assert_eq!(
            known_worktrees(
                &paths("/zed.git"),
                &[paths("/wt/alfa")],
                &bare,
                &bare,
                &absent,
            ),
            vec![paths("/wt/alfa"), paths("/wt/beta")]
        );
    }

    #[test]
    fn managed_worktree_path_needs_the_layout_zed_creates() {
        let main_path = Path::new(util::path!("/projects/app"));
        let is_managed =
            |path: &str| is_managed_worktree_path(Path::new(path), main_path, "../worktrees");

        assert!(is_managed(util::path!("/projects/worktrees/app/alfa/app")));
        assert!(is_managed(util::path!(
            "/projects/worktrees/app/team/alfa/app"
        )));
        assert!(!is_managed(util::path!("/projects/worktrees/app/app")));
        assert!(!is_managed(util::path!(
            "/projects/worktrees/app/alfa/other"
        )));
        assert!(!is_managed(util::path!(
            "/projects/worktrees/other/alfa/app"
        )));
        assert!(!is_managed(util::path!("/projects/app-alfa")));
    }

    #[test]
    fn repeated_main_path_is_not_a_worktree() {
        let open = PathList::new(&["/project", "/wt/a"]);
        assert_eq!(
            known_worktrees(
                &PathList::new(&["/project", "/project"]),
                std::slice::from_ref(&open),
                &[],
                &[],
                &[],
            ),
            vec![open]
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
