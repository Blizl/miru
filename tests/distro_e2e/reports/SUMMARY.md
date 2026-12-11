# Miru Multi-Distro E2E Verification Summary

- **Generated (UTC)**: `2026-12-11T10:07:01Z`

| Distro | Status | Target PAM | Checks | Drop-in | Host Intact | Pruned | Post-run `/` Free |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `debian12` | `PASS` | `gdm-password` | `13/13` | `False` | `True` | `True` | `27G free / 464G total (95% used)` |
| `ubuntu2404` | `PASS` | `gdm-password` | `13/13` | `False` | `True` | `True` | `27G free / 464G total (95% used)` |
| `mint22` | `PASS` | `cinnamon-screensaver` | `13/13` | `False` | `True` | `True` | `27G free / 464G total (95% used)` |
| `popos2404` | `PASS` | `cosmic-greeter` | `13/13` | `False` | `True` | `True` | `27G free / 464G total (95% used)` |
| `cachyos` | `PASS` | `sddm` | `13/13` | `False` | `True` | `True` | `27G free / 464G total (95% used)` |
| `fedora_vm` | `PASS` | `authselect (custom/miru)` | `16/16` | `False` | `True` | `True` | `27G free / 464G total (95% used)` |
| `nixos` | `PASS` | `security.pam.services.gdm-password (pam_harness --confdir)` | `11/11` | `False` | `True` | `True` | `27G free / 464G total (95% used)` |
