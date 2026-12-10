# Workflow runner decisions

This fork has no Blacksmith runners. Every workflow below either ran on a
`blacksmith-*` label or had a job that did, so each one has a recorded decision.
A workflow with a job-level `if:` that is always false never queues; it is kept
as upstream code without a runner change.

| Workflow                            | Decision                                                                                                          |
| ----------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| `ci.yml`                            | Retargeted to `ubuntu-24.04`; the one remaining macOS Blacksmith job is permanently skipped (`if: ${{ false }}`). |
| `deploy-relay.yml`                  | Disabled: upstream-only (`github.repository == 'pingdotgg/t3code'`).                                              |
| `desktop-macos-preview-publish.yml` | Disabled: preview publishing needs Blacksmith and Apple signing.                                                  |
| `desktop-macos-preview.yml`         | Disabled: `preview:mac` build needs Blacksmith.                                                                   |
| `mobile-android-apk.yml`            | Disabled: upstream-only (`github.repository == 'pingdotgg/t3code'`).                                              |
| `mobile-dev-client.yml`             | Disabled: upstream-only (`github.repository == 'pingdotgg/t3code'`).                                              |
| `mobile-eas-preview-build.yml`      | Disabled: only called by the disabled Mobile EAS Preview.                                                         |
| `mobile-eas-preview-fork.yml`       | Disabled: needs Blacksmith preview signing.                                                                       |
| `mobile-eas-preview.yml`            | Disabled: needs Blacksmith preview signing.                                                                       |
| `mobile-eas-production-build.yml`   | Disabled: only called by the disabled Mobile EAS Production.                                                      |
| `mobile-eas-production.yml`         | Disabled: upstream-only (`github.repository == 'pingdotgg/t3code'`).                                              |
| `mobile-fingerprint-check.yml`      | Retargeted to `ubuntu-24.04`; still runs on every PR.                                                             |
| `mobile-showcase-screenshots.yml`   | Disabled: manual macOS capture lane needs Blacksmith.                                                             |
| `publish-aur.yml`                   | Disabled: upstream-only (`github.repository == 'pingdotgg/t3code'`).                                              |
| `relay-preview-cleanup.yml`         | Disabled: relay previews are upstream infrastructure.                                                             |
| `relay-preview.yml`                 | Disabled: relay previews are upstream infrastructure.                                                             |
| `release-desktop.yml`               | Disabled: only called by the upstream-only Release workflow.                                                      |
| `release.yml`                       | Disabled: upstream-only (`github.repository == 'pingdotgg/t3code'`).                                              |
| `web-preview.yml`                   | Retargeted to `ubuntu-24.04`.                                                                                     |
| `windows-tests.yml`                 | Retargeted to `windows-latest`; still manual-only.                                                                |
