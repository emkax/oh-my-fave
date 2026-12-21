# Arsitektur Struktur Folder & Audit Menyeluruh 8 Role

> Tanggal audit: `2026-12-21` · Referensi ADR: [`../adr/0007-folder-structure-navigation-architecture.md`](../adr/0007-folder-structure-navigation-architecture.md)

## 1. Arsitektur Navigasi Folder (Cepat & Hemat Token)

```mermaid
flowchart TD
  CLI["ohmyfave structure {map, audit, scaffold}"] --> CTX["harness-context::structure"]
  WF["harness-workflow (intake, pm, verify_folder_structure_gate)"] --> CTX
  CTX --> MAN["TaskContextManifest (FolderNavigation = stable prefix)"]
  CTX --> PACK["ContextPack.folder_map (max 400 est tokens)"]
  AGENT["ohmyfave-agent (harness-agent::nav)"] --> PROMPT["# Workspace Map (max 500 est tokens)"]
  AGENT --> SLASH["/map [depth] (0 LLM calls)"]
  AGENT --> LS["ls { summaries: true }"]
```

### Prinsip Desain Utama
1. **Single-pass, bounded I/O (`2,048` byte prefix):** Scanner hanya membaca 2 KB pertama dari panduan `.md` utama tiap folder (`README.md` > `README.MD` > `INDEX.md` > `AGENTS.md` > `AGENTS.MD` > `ARCHITECTURE.md` > `ARCHITECTURE.MD` > `*.md` pertama) untuk mengekstrak ringkasan 1 baris — tidak pernah membaca seluruh isi repo ke prompt.
2. **Stable-prefix prompt caching:** `ContextLayerKind::FolderNavigation` ditempatkan tepat setelah `WorkspaceInvariant` sebagai layer *stable prefix* (dan *optional* agar tidak mematahkan budget window ketat).
3. **Skip aman & fail-closed:** Folder `.git`, `target`, `node_modules`, `dist`, `build`, `.harness-state`, `.ohmyfave`, `.next`, `.turbo`, `vendor`, `__pycache__`, `.venv`, `out`, `coverage`, folder kosong, dan symlink selalu dilewati.
4. **Scaffold non-destruktif berbasis policy:** `scaffold_missing_folder_guides` default `dry_run = true`, tidak pernah menimpa `.md` yang sudah ada, dan jika `--role <role>` diberikan, hanya menulis di dalam `allowed_write_globs` role tersebut.
5. **Struktur output otomatis untuk proyek yang dihasilkan harness:**
   - `to-create/{README.md, requests/README.md, examples/README.md, generated/README.md}` dibuat idempoten oleh `init_to_create_workspace`.
   - `to-create/generated/<plan-id>/` kini otomatis menyertakan `README.md` (urutan baca untuk agent) dan `FOLDER-STRUCTURE.md` (peta folder target & owning role dari `tickets.write_paths`), ikut dicek policy PM dan di-hash ke `manifest.json`.

---

## 2. Hasil Audit Nyata pada Repo `oh-my-fave`

Diukur langsung menggunakan `.\target\debug\ohmyfave.exe structure audit` (`chars_div_4_estimate`, **bukan** token billing provider):

| Scope Scan | Folder Terdokumentasi | Coverage | Raw Baseline | Compact Map | Penghematan Token | Temuan |
|---|---|---|---|---|---|---|
| Depth 1 (top-level) | `12 / 13` | `92.31%` | `~4,576` tok | `~408` tok | **`91.08%`** | 1 missing (`.github/`) |
| Depth 2 | `32 / 57` | `56.1%` | `~16,136` tok | `~584` tok | **`96.4%`** | sub-folder `crates/*`, `gui/*`, `config/templates/` |
| Depth 6 (penuh) | `34 / 99` | `34.3%` | `~18,520` tok | `~584` tok | **`96.8%`** | 65 missing, 0 empty, **1 oversized** (`crates/harness-agent/README.md` = `19,445` bytes) |

> **Catatan:** Pada depth 1, sebelum dogfooding hanya `docs/` (6 `.md`) dan `schemas/` (`README.md`) yang memiliki panduan `.md` top-level (`2/13`). Setelah 13 `README.md` ringkas ditambahkan (`config/`, `config/roles/`, `config/mcp/`, `crates/`, `docs/`, `docs/architecture/`, `skills/`, `workflows/`, `scripts/`, `pi-bridge/`, `gui/`, `fixtures/`, `benchmarks/`), coverage top-level naik menjadi `12/13` (`92.31%`).

### Temuan Konkret Repo yang Perlu Dilengkapi
- **Top-level:** `.github/` dan `.github/workflows/` belum memiliki `README.md`.
- **Oversized guide:** `crates/harness-agent/README.md` (`19,445` bytes > batas `12 KB`) sebaiknya dipecah (ringkasan navigasi pendek di `README.md`, detail operator/RPC/parity dipindah ke `docs/agent-guide.md`).
- **65 sub-folder belum ber-`README.md`:** terutama `crates/harness-*/{src,tests}/`, `gui/{desktop,e2e,server,tests,web}/`, `pi-bridge/{src,tests}/`, `config/templates/`, `workflows/builtin/`, `fixtures/demo-app/*`, `benchmarks/pi-*`. Dapat di-bootstrap bertahap dengan `ohmyfave structure scaffold --dir . --max-depth 4` (preview dulu, lalu `--apply`).
- **Ringkasan `schemas/README.md`:** Baris pertama teksnya dimulai dari item bernomor `1. **Security-sensitive schemas**...`; tambahkan 1 kalimat intro tujuan folder tepat di bawah heading agar ekstraksi ringkasan 1 baris jauh lebih informatif.

---

## 3. Audit Menyeluruh 8 Role: Kelebihan (Pros) & Kelemahan yang Perlu Dilengkapi

### Ringkasan Matriks

| Role | Write Scope (`config/roles/*.toml`) | Exec Profiles | Status Policy | Kesiapan Navigasi `.md` |
|---|---|---|---|---|
| `project-manager` | `to-create/generated/**` | *(none)* | Kuat (approval wajib untuk GitHub) | Tinggi (`README.md` + `FOLDER-STRUCTURE.md` otomatis) |
| `back-end` | `server/**`, `contracts/**`, `migrations/**` | `backend-unit`, `backend-lint`, `backend-migrate-sandbox` | Kuat (kontrak butuh approval) | Menengah (perlu auto-check doc sebelum handoff) |
| `front-end` | `web/**`, `frontend/**`, `contracts/**` | `frontend-unit`, `frontend-lint`, `frontend-build` | Kuat (wajib cek kontrak API) | Menengah (perlu auto-check doc + browser live) |
| `testing` | `tests/**`, `reports/**` | `integration-gate`, `e2e-gate`, `security-gate` | Sangat kuat (independen SHA) | Tinggi (kini ada `verify_folder_structure_gate`) |
| `god-mode` | *(none / delegasi)* | *(none)* | Kuat (bounded, anti-rekursi) | Tinggi (lihat katalog penuh tanpa load semua body) |
| `reviewer` | `reports/reviews/**` | *(none / read-only)* | Kuat (zero source write) | Menengah (belum otomatis flag missing `.md` di diff) |
| `security` | `reports/security/**` | `security-gate` | Kuat (`run_security_audit` approval) | Rendah–Menengah (butuh integrasi SAST/audit nyata) |
| `devops` | `infra/**` | `integration-gate` | Sangat aman (`deploy_production` denied) | Rendah–Menengah (command profile masih terbatas) |

---

### 3.1 `project-manager`
- **Pros:**
  - Memisahkan input *untrusted* (`to-create/requests/`, `examples/`) dari output (`to-create/generated/<plan-id>/`) dengan hash SHA-256, batas ukuran, proteksi symlink, dan *prompt-injection framing*.
  - Otomatis menghasilkan 12 artefak inti + sekarang `README.md` & `FOLDER-STRUCTURE.md` dengan keterlacakan `REQ -> AC -> ticket -> CSV/JSON`.
  - Repair loop validasi skema terbatas (`max_repair_rounds`) dan tidak bisa menulis source code atau menjalankan shell bebas.
  - Sinkronisasi GitHub Projects v2 memakai dry-run preview + approval eksplisit + outbox rekonsiliasi anti-duplikasi.
- **Kelemahan / Perlu Dilengkapi:**
  - Generator PM default di mode offline masih memakai `DeterministicFixturePmGenerator`; integrasi live LLM end-to-end dengan schema repair nyata masih credential-gated & belum terverifikasi di produksi.
  - `FOLDER-STRUCTURE.md` masih menebak folder dari prefix `write_paths` tiket — belum mendukung hirarki sub-folder detail (mis. `server/src/modules/<domain>/`) atau konvensi framework target (Next.js, NestJS, Rust Cargo).
  - Belum ada validator otomatis yang menolak approval plan bila daftar `open_decisions` masih memiliki item *blocking* lintas bahasa/format.

### 3.2 `back-end`
- **Pros:**
  - Eksekusi terisolasi di Git worktree per tiket + exclusive write-scope lease sehingga paralel dengan `front-end` aman.
  - Broker filesystem & command berbasis argv (tanpa shell interpolation) + redaksi rahasia + bukti log *content-addressed*.
  - Perubahan `contracts/**` wajib melalui approval eksplisit (`requires_approval = ["write_shared_contract"]`).
  - Mendapat `ContextPack.folder_map` yang memprioritaskan folder `server/**`, `contracts/**`, `migrations/**`.
- **Kelemahan / Perlu Dilengkapi:**
  - `allowed_write_globs` hard-coded ke `server/**`, `contracts/**`, `migrations/**`; proyek nyata dengan layout `src/`, `crates/`, `backend/`, `api/`, atau `prisma/` perlu mapping per-proyek otomatis dari `project config` atau `FOLDER-STRUCTURE.md`.
  - Tidak otomatis memperbarui `README.md` di folder baru saat tiket membuat modul baru (kini baru berupa audit, belum wajib di `BackendRunner` sebelum `implementation_ready`).
  - Koneksi sandbox database (Postgres/SQLite ephemeral per tiket) belum di-wire penuh ke `backend-migrate-sandbox` di host Windows.

### 3.3 `front-end`
- **Pros:**
  - Fail-closed bila kontrak API yang dirujuk (`contract_refs`) belum ada di worktree (otomatis `Blocked`).
  - Memiliki checklist state UI (`loading`, `empty`, `error`, `success`, `accessibility_checked`) dan validasi hash bukti screenshot PNG (`store_screenshot_evidence`).
  - Terpisah ketat dari write scope backend (`write_backend_source` denied).
- **Kelemahan / Perlu Dilengkapi:**
  - `allowed_write_globs` hanya `web/**`, `frontend/**`, `contracts/**` — repo dengan `app/`, `src/components/`, `packages/ui/`, atau `gui/` belum cocok tanpa custom role.
  - `browser_preview` dan screenshot Playwright masih berbasis fixture/mock di offline suite; belum ada runner browser headless otomatis untuk verifikasi visual & aksesibilitas (axe-core) real-time.
  - Tidak memiliki kewajiban otomatis membuat/memperbarui `README.md` komponen saat menambah folder UI baru.

### 3.4 `testing`
- **Pros:**
  - Verifikasi dijalankan oleh `TrustedVerificationRunner` independen di detached Git worktree pada **exact integrated SHA**, kebal terhadap klaim teks agent (*prose cannot pass gate*).
  - Invalidation otomatis jika ada commit baru, serta bukti log ter-hash + penciptaan `DefectReport` otomatis.
  - Kini memiliki helper `verify_folder_structure_gate` untuk mengaudit kepatuhan `.md`, file kosong, ukuran panduan, dan broken relative links.
- **Kelemahan / Perlu Dilengkapi:**
  - `verify_folder_structure_gate` belum di-wire otomatis sebagai gate wajib default di dalam pipeline `IntegrationCoordinator` / `TrustedVerificationRunner` (baru tersedia sebagai helper & CLI `--strict`).
  - Profil `e2e-gate` dan `security-gate` sangat bergantung pada tooling eksternal yang tersedia di host (Docker daemon / browser / `cargo-audit`).
  - Belum ada deteksi *flaky test* atau pemisahan ringkasan failure (hemat token) untuk log test yang sangat panjang sebelum dikirim balik ke loop rework.

### 3.5 `god-mode`
- **Pros:**
  - Bounded supervisor: tidak dapat menulis source code langsung, tidak dapat menjalankan shell bebas, dan tidak dapat melakukan *recursive spawning* tanpa batas.
  - Melihat seluruh katalog skill/role secara metadata tanpa memboroskan token memuat seluruh body `SKILL.md`.
  - Dispatch DAG deterministik di Rust (bukan dari prosa LLM) dengan batas concurrency (default 2) dan repair round (default 2).
- **Kelemahan / Perlu Dilengkapi:**
  - Tidak memiliki write scope untuk menambal dokumentasi lintas-role (`README.md` root atau folder `shared`) — setiap folder `shared` harus didelegasikan atau dijalankan operator via `ohmyfave structure scaffold --apply`.
  - Pemilihan delegasi otomatis untuk **custom role** di luar 8 role bawaan belum penuh terintegrasi dengan `DagScheduler`.
  - Pelaporan token & biaya lintas banyak worker paralel masih memakai estimasi `chars_div_4_estimate` ketika usage provider tidak tersedia.

### 3.6 `reviewer`
- **Pros:**
  - Benar-benar read-only terhadap source code (`allowed_write_globs = ["reports/reviews/**"]`, `allowed_command_profiles = []`).
  - Memiliki tool terfokus (`git_diff_read`, `contract_inspect`, `docs_search`) dan kemampuan memproduksi `ReviewFinding` terstruktur dengan severity/confidence/evidence.
- **Kelemahan / Perlu Dilengkapi:**
  - `git_diff_read` belum otomatis menyertakan temuan `StructureAuditReport` (mis. folder baru tanpa `README.md` atau link relatif rusak pada diff).
  - Tidak bisa menjalankan linter/typecheck ringan *read-only* (karena `allowed_command_profiles = []`) sehingga temuan tipe/format sepenuhnya bergantung pada output `testing`/`back-end`/`front-end`.
  - Belum ada format output review yang langsung terhubung ke komentar inline GitHub PR review API.

### 3.7 `security`
- **Pros:**
  - Zero source edits (`reports/security/**` saja), `deploy_production` denied, dan `run_security_audit` membutuhkan approval eksplisit.
  - Dilengkapi redaksi secret otomatis (`Redactor`), proteksi SSRF, dan regression suite adversarial (`security_regressions.rs`).
- **Kelemahan / Perlu Dilengkapi:**
  - Tooling lokal seperti `cargo-audit` / `semgrep` / `gitleaks` tidak selalu terpasang di host Windows — ketika absen, pemeriksaan live audit masih berstatus unverified/blocked.
  - `allowed_command_profiles` hanya berisi `["security-gate"]`; belum ada profil granular untuk dependency scan vs secret scan vs SAST.
  - Pemindaian secret belum berjalan sebagai *pre-commit/pre-write hook* otomatis untuk `README.md` baru yang dihasilkan scaffold/agent (walau scaffold hanya menulis nama file & link relatif).

### 3.8 `devops`
- **Pros:**
  - Pembatasan ketat: `deploy_production` diblokir global, `preview_infra` memerlukan approval eksplisit, write scope terisolasi di `infra/**`.
  - Aman untuk preview perubahan CI/CD & konfigurasi infrastruktur tanpa risiko deploy otomatis.
- **Kelemahan / Perlu Dilengkapi:**
  - `allowed_command_profiles` masih memakai `["integration-gate"]` yang generik — belum memiliki profil khusus seperti `ci-lint`, `docker-validate`, `terraform-plan`, atau `release-dry-run`.
  - `allowed_write_globs = ["infra/**"]` tidak mencakup `.github/workflows/**`, `Dockerfile*`, atau `scripts/**`, sehingga perbaikan CI/CD nyata sering terblokir out-of-scope.
  - Belum ada isolasi container/SBPL yang aktif & terverifikasi di host Windows (Docker daemon berhenti → fail-closed `IsolationUnavailable`).

---

## 4. Prioritas Penguatan Selanjutnya

1. **Configurable `write_globs` per-proyek** (atasi gap rigid `server/**`, `web/**`, `infra/**` pada BE/FE/DevOps).
2. **Pecah `crates/harness-agent/README.md` (<12 KB)** dan lengkapi `README.md` pada `.github/` & `.github/workflows/`.
3. **Wire `verify_folder_structure_gate` opsional/ketat** ke dalam `IntegrationCoordinator` dan `reviewer` diff report (agar setiap PR/tiket baru menjamin folder `.md` & zero broken links).
4. **Ringkasan log test gagal yang terkompresi** untuk role `testing` agar hemat token pada siklus rework.
5. **Profil command granular untuk `devops` & `security`** (`ci-lint`, `secret-scan`, `dep-audit`) dan verifikasi isolasi container (`docker`) / Playwright E2E di CI Linux.
