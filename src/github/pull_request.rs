/// A PR's identity stays the same across terminal links, branch lookups and
/// GitHub's detail response.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PullRequest {
    owner: String,
    repository: String,
    pub number: u64,
}

impl PullRequest {
    pub fn repository(&self) -> String {
        format!("{}/{}", self.owner, self.repository)
    }

    pub fn url(&self) -> String {
        format!(
            "https://github.com/{}/pull/{}",
            self.repository(),
            self.number
        )
    }

    /// Finds direct GitHub links in terminal text, including links to a PR's
    /// Files or Checks page. Repository names and numbers identify the PR.
    pub fn in_text(text: &str) -> impl Iterator<Item = Self> + '_ {
        const HOST: &str = "github.com/";
        text.match_indices(HOST).filter_map(|(at, _)| {
            let prefix = &text[..at];
            if !prefix.ends_with("https://")
                && !prefix.ends_with("http://")
                && prefix.chars().next_back().is_some_and(|c| {
                    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '@')
                })
            {
                return None;
            }
            let mut parts = text[at + HOST.len()..].splitn(4, '/');
            let (owner, repository) = (parts.next()?, parts.next()?);
            if !is_name(owner) || !is_name(repository) || parts.next()? != "pull" {
                return None;
            }
            let number_and_suffix = parts.next()?;
            let suffix = number_and_suffix.trim_start_matches(|c: char| c.is_ascii_digit());
            if suffix.starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')) {
                return None;
            }
            let number = number_and_suffix[..number_and_suffix.len() - suffix.len()]
                .parse()
                .ok()?;
            (number > 0).then(|| Self {
                owner: owner.to_ascii_lowercase(),
                repository: repository.to_ascii_lowercase(),
                number,
            })
        })
    }
}

fn is_name(part: &str) -> bool {
    !matches!(part, "" | "." | "..")
        && part
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_multiple_repositories_and_normalizes_pr_links() {
        let links = PullRequest::in_text(
            "(https://github.com/ACME/Widgets/pull/12/files)\n\
             github.com/acme/another/pull/12?tab=checks\n\
             https://notgithub.com/acme/widgets/pull/3\n\
             https://github.com/acme/widgets/pull/4abc\n\
             https://github.com/acme/../pull/5",
        )
        .map(|pr| pr.url())
        .collect::<Vec<_>>();
        assert_eq!(
            links,
            [
                "https://github.com/acme/widgets/pull/12",
                "https://github.com/acme/another/pull/12",
            ],
        );
    }
}
