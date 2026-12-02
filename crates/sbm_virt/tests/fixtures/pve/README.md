# PVE fixtures

Captured JSON API responses for the PVE client, hardware, backup, and storage
tests. Most captures came from **PVE 9.2.2** (`pve-manager/9.2.2/b9984c6d90a4bd80`).
The host ran VMs 100 and 101 and container 200, alongside temporary guests and
resources named `sb*` that were removed after capture.

Each fixture retains the endpoint's JSON `data` value with formatted whitespace.

| File | Endpoint | Notes |
| --- | --- | --- |
| `node_storage.json` | `GET /nodes/{node}/storage` | the node's storages |
| `storage_config.json` | `GET /storage` | the cluster's storage configuration (paths, `vgname`/`thinpool`) |
| `content_local.json`, `content_local_lvm.json` | `GET /nodes/{node}/storage/{id}/content` | an ISO on `local`, a disk on `local-lvm` |
| `network.json` | `GET /nodes/{node}/network` | the node's interfaces: `vmbr0` with the management address on `nic0` |
| `hw_vm_config.json`, `hw_vm_pending.json` | `GET /nodes/{node}/qemu/{vmid}/config`, `.../pending` | a VM's configuration and what its running instance has instead |
| `hw_vm_devices_config.json` | `GET /nodes/{node}/qemu/{vmid}/config` | a VM with USB, PCI and a TPM |
| `hw_ct_config.json`, `hw_ct_pending.json` | `GET /nodes/{node}/lxc/{vmid}/config`, `.../pending` | a container's |
| `hw_ct_config_mp_delete.json`, `hw_ct_pending_mp_delete.json` | the same | a mount point removed while it runs: pending deletion |
| `hardware_usb.json`, `hardware_pci.json` | `GET /nodes/{node}/hardware/usb`, `.../pci` | the node's devices |
| `mapping_usb.json`, `mapping_pci.json` | `GET /cluster/mapping/usb`, `.../pci` | resource mappings |
| `node_storage_p8.json` | `GET /nodes/{node}/storage` | an older capture with `lvmthin` and a `dir`; only `local` holds backups |
| `backup_content.json` | `GET /nodes/{node}/storage/local/content?content=backup&vmid=` | one `vzdump` archive, with `notes`, `size`, `subtype`, `vmid` |
| `snapshots_qemu.json`, `snapshots_none.json` | `GET /nodes/{node}/qemu/{vmid}/snapshot` | includes a snapshot with `vmstate: 1` and a guest with no snapshots |
| `snapshot_config.json`, `snapshot_current_config.json` | `GET /nodes/{node}/qemu/{vmid}/snapshot/{name}/config` | a saved configuration and the current configuration used to test the diff |
| `backup_job_fields.json` | `GET /cluster/backup` | one job that names its guests: `vmid` a comma list, `prune-backups` an object of strings, `notes-template` with PVE's `{{guestname}}` variables, `mailnotification` |
| `backup_jobs_all.json` | `GET /cluster/backup` | the same job plus one with `all: 1`, `exclude` and `enabled: 0` — the two shapes `BackupJob::takes` distinguishes |
| `backup_jobs.json` | `GET /cluster/backup` | one disabled job of one guest, with `prune-backups` |

`GET /cluster/jobs/schedule-analyze` is not a fixture: its answers are the
table in `tests/backup.rs`, one line per value the host was asked about.
