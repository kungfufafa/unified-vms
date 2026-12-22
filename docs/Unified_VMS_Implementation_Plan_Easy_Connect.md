# Unified VMS — Easy Connect v2 untuk web, desktop dan mobile

**Sasaran** • Hubungkan akun Hik-Connect, DMSS, EZVIZ dan Imou Life yang sudah dimiliki pengguna. Pilih kamera, periksa gambar, lalu impor ke lokasi. Semua jalur baru yang dirilis harus dapat digunakan tanpa VPN, pendaftaran developer oleh pengguna maupun pengelola VMS, API key pribadi atau token manual.  
**Acuan** • [kungfufafa/unified-vms · main · 387b6bd](https://github.com/kungfufafa/unified-vms/tree/387b6bda587f6e109231a8ba3de34e37c125e7fd) • 21 Desember 2026  
**Status** • Rencana pengembangan berdasarkan inspeksi kode dan dokumentasi. Pengujian perangkat fisik masih harus dilakukan.

## 1. Keputusan produk

**Perubahan dari v1** • Login akun existing menjadi pekerjaan P0 untuk keempat vendor. Web dan mobile masuk tahap pertama bersama desktop. Mobile mengikuti web responsif/PWA melalui gateway yang sudah ada. Aplikasi native Android/iOS terpisah tidak diperlukan dalam tahap ini.

Pada layar **Tambah koneksi**, tampilkan **Hubungkan akun**, **Cari di jaringan**, **Pindai QR / ketik SN** dan **Masukkan IP**. Ingat lokasi terakhir yang masih boleh diakses. Jangan paksa pengguna menghubungkan akun bila kamera dapat ditambahkan langsung. Gunakan bahasa antarmuka yang sudah dipakai aplikasi. Teks Indonesia di dokumen ini adalah contoh.

| Kebutuhan | Keputusan rilis pertama |
|---|---|
| Empat merek di LAN | Prioritas utama. Gunakan adapter yang tersedia dan tampilkan kemampuan sesuai perangkat. Uji tanpa internet setelah layanan lokal perangkat aktif. |
| Dahua dan Imou di luar LAN | Tawarkan P2P berdasarkan SN dengan label eksperimental sampai lulus uji per model. Jalur ini bergantung pada layanan vendor. |
| Hikvision dan EZVIZ di luar LAN | Tanpa token, tawarkan gateway yang sudah terhubung ke jaringan kamera dan dapat dijangkau pengguna melalui HTTPS. Jika tidak ada, jelaskan batasan sebelum meminta kata sandi. |
| Semua vendor di cabang tanpa gateway, VPN atau akun developer | Belum tersedia jalur universal. Jangan menjanjikan akses hanya dengan QR. |
| Login akun existing | Mulai validasi semua vendor pada PR 1. Aktifkan per vendor dan per kemampuan yang terbukti. Tampilkan pilihan impor untuk kamera yang diizinkan. Akses video diuji terpisah. |

Gateway bersifat opsional. Gateway cabang memerlukan host di lokasi dan akses HTTPS yang sudah disiapkan. Jika cabang berada di balik CGNAT tanpa jalur masuk, memasang gateway saja belum menyelesaikan akses jarak jauh. Jangan membuka port kamera atau mengubah router secara otomatis.

### 1.1 Perjalanan pengguna di tiga platform

| Platform | Langkah utama | Perilaku khusus |
|---|---|---|
| Desktop GPUI lokal | Hubungkan akun → pilih vendor → masuk → pilih kamera atau recorder → preview → simpan | Gunakan browser sistem jika vendor mendukung. Discovery dan video berjalan dari PC. Impor massal memakai checkbox, pencarian dan satu preview aktif. |
| Web dan desktop mode remote | Pilih gateway → hubungkan akun → tinjau daftar → pilih lokasi → simpan | Tampilkan nama gateway dan jaringan yang dipindai. Sesi vendor disimpan oleh gateway. Operator lain hanya melihat kamera sesuai izin VMS. |
| Mobile web/PWA | Pilih akun atau pindai → selesaikan verifikasi → pilih kamera → lihat gambar → simpan | Gunakan tampilan satu kolom, tombol bawah yang mudah dijangkau, kamera belakang, galeri dan SN manual. Pulihkan langkah aktif ketika kembali dari browser atau aplikasi vendor. |

**Target kemudahan** • Sesudah akun ditautkan pada gateway, pengguna yang berhak dapat membuka kamera dari web, PWA dan desktop remote tanpa memasukkan ulang kredensial vendor. Desktop lokal memiliki penyimpanan sendiri. Untuk menggunakan koneksi yang sama, pilih mode gateway. Jangan menyinkronkan rahasia antarinstalasi.

### 1.2 Validasi akun per vendor

Status awal seluruh baris adalah **belum terverifikasi di Unified VMS**. Contoh komunitas menjadi referensi alur. Jangan menyimpulkan bahwa endpoint, izin atau ketersediaan regional sama dengan aplikasi resmi.

| Vendor | Eksperimen P0 dengan akun existing Indonesia | Keputusan bila ada batasan |
|---|---|---|
| EZVIZ | Mulai dari [Home Assistant EZVIZ](https://www.home-assistant.io/integrations/ezviz/). Uji login, verifikasi tambahan, daftar kamera dan pencocokan dengan IP lokal. Uji video dari jaringan lain secara terpisah. | Jika hanya inventaris yang tersedia, tampilkan “Akun terhubung · perlu akses kamera”. Tawarkan RTSP lokal atau gateway yang dapat menjangkau kamera. |
| Imou Life | Pelajari [UI komunitas](https://github.com/home-assistant-plugins/imou-life). Uji akun, pemilihan perangkat, izin pihak ketiga, kebutuhan password kamera dan sesi P2P. | Jika akses remote ditolak, tampilkan panduan izin di bawah. Gunakan SN langsung hanya bila didukung. [Integrasi resmi yang membutuhkan AppId](https://github.com/Imou-OpenPlatform/Imou-Home-Assistant) tidak memenuhi syarat. |
| Hik-Connect | Uji kelayakan akun personal, OTP, hak perangkat yang dibagikan, enumerasi recorder dan channel. [Proyek komunitas](https://github.com/tomasbedrich/home-assistant-hikconnect) sudah tidak aktif dipelihara. | Jika hanya tersedia kredensial proyek atau Team khusus developer, hentikan jalur tersebut. Tawarkan SADP, IP atau gateway. Jangan menerima password akun sebagai token cloud. |
| DMSS | Verifikasi apakah pengguna bisa memberi izin daftar perangkat melalui akun DMSS tanpa kredensial developer. Bandingkan dengan [alur SN SmartPSS Lite](https://www.dahuawiki.com/SmartPSS_Lite/SmartPSS_Lite_P2P_Setup) dan [QR DMSS](https://dahuawiki.com/DMSS/Add_Dahua_Device_via_P2P). | Belum ada bukti dari referensi bahwa VMS dapat mengimpor akun DMSS. Jika akses akun tidak tersedia, beri pilihan SN P2P atau LAN dengan password perangkat. Jangan menandai ini sebagai login DMSS. |

**Izin Imou** • [Pengumuman resmi](https://www.imou.com/en/isrc/39) menjelaskan penerapan bertahap mulai 1 Desember 2026. Untuk perangkat terdampak, pemilik membuka Imou Life di mobile atau PC, memilih **Me → Settings → Account and Security → Third-Party Client Authorization**, mengaktifkan izin kamera yang dipilih, lalu kembali dan menekan **Coba lagi**. Pertahankan pilihan kamera. Jika penyebab belum diketahui, tampilkan pemeriksaan jaringan dan izin tanpa menyatakan izin pasti ditolak.

### 1.3 Kapan opsi akun boleh ditampilkan

| Bukti per vendor dan wilayah | Tampilan yang diizinkan |
|---|---|
| Belum ada metode yang memenuhi syarat | Pada kartu vendor tampilkan “Login akun belum tersedia” dan satu tindakan alternatif yang berfungsi. Jangan tampilkan formulir login percobaan kepada pengguna umum. |
| Login berhasil, daftar perangkat belum dapat dibaca | Simpan hasil hanya di laporan pengujian. Jangan rilis alur impor. |
| Login dan daftar perangkat berhasil | Tawarkan “Impor daftar kamera” dengan penjelasan kebutuhan LAN, izin atau password perangkat sebelum penyimpanan. |
| Satu frame tampil di LAN | Beri label “Live lokal” untuk perangkat tersebut. |
| Satu frame tampil dari jaringan berbeda dan sesi bisa dipulihkan | Beri label “Live jarak jauh” beserta metode yang diuji, misalnya P2P atau gateway. |

## 2. Audit kode yang menjadi dasar

Semua path relatif terhadap root repo. Saat memulai pekerjaan, bandingkan HEAD dengan commit acuan dan perbarui daftar ini jika implementasi berubah.

| Area | Yang tersedia | Tindakan |
|---|---|---|
| [Desktop](https://github.com/kungfufafa/unified-vms/tree/387b6bd/apps/desktop/src) | `device_wizard.rs` memakai Brand → Connect → Review, pekerjaan latar belakang dan nomor generasi untuk menolak hasil lama. Aturan ada di `device_rules.rs`. | Ubah urutan pilihan. Pertahankan Edit, Check, pin sertifikat dan pembatalan. Bedakan login VMS dan kredensial perangkat. |
| `apps/desktop/src/label_qr.rs` | Parser foto untuk `HikConnect`, `EzvizCloud`, `DahuaEasy4ip`, `Imou`. Hanya Imou meneruskan safety code ke kolom rahasia. | Pakai hasil SN untuk pencocokan LAN atau P2P yang didukung. Pertahankan validasi vendor dan penolakan foto ambigu. |
| [Vendor](https://github.com/kungfufafa/unified-vms/tree/387b6bd/crates/vms-vendors/src) | `discovery.rs` menjalankan ONVIF WS-Discovery dan Hikvision SADP tanpa kredensial. Tersedia `hikvision.rs`, `dahua.rs`, `ezviz.rs`, `onvif.rs`, `rtsp.rs`, `p2p.rs` dan `dahua_p2p.rs`. | Gunakan fungsi yang ada. Hasil discovery kosong tetap memberi akses ke IP manual. |
| [Cloud](https://github.com/kungfufafa/unified-vms/blob/387b6bd/crates/vms-vendors/src/cloud.rs) | Hik-Connect dan EZVIZ Cloud meminta domain regional serta token. QR hanya membantu membaca identitas. | Keluarkan jalur token dari alur cepat. Jaga konfigurasi lama tetap dapat dibuka, diuji dan diedit. |
| [Application](https://github.com/kungfufafa/unified-vms/blob/387b6bd/crates/vms-application/src/devices.rs) | `discover_devices`, `test_device`, `test_device_with_rtsp_paths`, `test_rtsp_device`, `add_device`, penyimpanan rahasia OS dan penanganan sertifikat. | Pertahankan pemisahan uji dan simpan. Gunakan satu kebijakan pemilihan metode untuk desktop dan gateway. |
| [Gateway](https://github.com/kungfufafa/unified-vms/blob/387b6bd/apps/gateway/src/parity.rs) | `POST /api/devices/discover` memanggil discovery selama 3 detik. | Tampilkan lokasi pemindaian. Manfaatkan endpoint yang ada dan cek hak akses sebelum menampilkan hasil. |

[INSTALL.md](https://github.com/kungfufafa/unified-vms/blob/387b6bd/docs/INSTALL.md) menjelaskan input token. [COMPATIBILITY.md](https://github.com/kungfufafa/unified-vms/blob/387b6bd/docs/COMPATIBILITY.md) masih mencatat keterbatasan cloud dan bukti perangkat nyata. Pada Dahua DH-XVR1A08, ada bukti parsial sesi P2P dan informasi perangkat. Tampilan live serta rekaman belum terbukti dari pemeriksaan itu. Jadikan gambar yang benar-benar tampil sebagai ukuran keberhasilan.

## 3. Koneksi langsung per vendor

| Vendor | Jalur utama | Yang diminta dari pengguna | Jika gagal |
|---|---|---|---|
| Hikvision, HiLook, HiWatch | SADP atau ONVIF → pilih IP → ISAPI dan RTSP | Username dan password perangkat. Untuk recorder, tampilkan channel hasil probe. | Izinkan IP manual. Bila hanya ada SN, cocokkan dengan hasil LAN yang memberikan identitas tepercaya. Bila tidak cocok, tawarkan pilih manual atau gateway. |
| Dahua | LAN → CGI dan RTSP. Di luar LAN → `DahuaEasy4ip` | Akun perangkat. Untuk P2P tambahkan SN dari foto atau ketikan. | Tunjukkan apakah sesi P2P gagal, kredensial ditolak, atau video tidak muncul. Pertahankan cabang live-only untuk kamera tanpa CGI bila tersedia. |
| EZVIZ | Pilih IP lokal → gunakan adapter EZVIZ dan pencarian path bawaan | Kode verifikasi perangkat bila diperlukan. Jangan minta password akun EZVIZ pada jalur LAN. | Pandu pemeriksaan layanan RTSP sesuai model. Jika format sesi atau SDP gagal diproses, tampilkan masalah kompatibilitas video. Jangan menyimpulkan password salah. |
| Imou | QR atau SN → `Imou` P2P. Untuk LAN, tawarkan ONVIF atau RTSP hanya jika perangkat mendukungnya. | Safety code tersamarkan atau password perangkat yang sudah diganti. | Jika safety code ditolak, hentikan percobaan. Izinkan pengguna mengganti password dan mencoba lagi. Uji jalur lokal terpisah dari P2P. |

**Aturan penting** • Hasil discovery dapat tidak berisi SN. Jangan menyamakan perangkat hanya dari merek, nama atau potongan SN. Jangan mengirim rahasia ke kandidat secara otomatis. Jika ada beberapa kecocokan, pengguna memilih alamat tujuan sebelum uji.

## 4. Alur layar dan keputusan koneksi

### 4.1 Hubungkan akun existing

1. **Pilih vendor dan akun**. Tampilkan akun tertaut dengan nama tersamarkan, lokasi dan waktu sinkronisasi. Pilih akun atau “Tambah akun lain”. Deteksi wilayah jika didukung atau minta wilayah akun ketika diperlukan.
2. **Masuk dan beri izin**. Pakai alur vendor yang memang tersedia untuk klien ini. Selesaikan OTP, CAPTCHA dan persetujuan di antarmuka vendor bila diwajibkan. Pertahankan lokasi dan pilihan saat kembali. Sediakan Batal, Kedaluwarsa dan Coba lagi.
3. **Pilih kamera**. Kelompokkan berdasarkan recorder, bedakan milik sendiri dan dibagikan jika datanya tersedia. Tampilkan online, offline, sudah ditambahkan dan butuh izin. Pilih semua hanya mencakup perangkat yang boleh diimpor. Kamera baru hasil sinkronisasi tidak otomatis dibagikan.
4. **Cek gambar**. Uji satu kamera pilihan. Jika video memerlukan kode verifikasi atau password perangkat, beri tahu nama perangkat dan alasannya. Jangan mencoba password akun ke kamera. Jika hanya metadata yang tersedia, minta persetujuan eksplisit sebelum menyimpan inventaris tanpa video.
5. **Impor ke lokasi**. Tampilkan jumlah dipilih, tersedia, duplikat dan gagal. Contoh hasil 12 dipilih → 9 tersimpan, 2 sudah ada, 1 butuh izin. “Coba lagi” hanya untuk item gagal. Sediakan “Lihat kamera” jika sudah ada gambar.
6. **Kelola koneksi**. Sediakan sinkronisasi manual, status sesi, masuk ulang dan putuskan akun. Saat akun diputus, hentikan akses berbasis akun tersebut, hapus rahasia terkait, pertahankan konfigurasi lokal yang punya izin sendiri. Jelaskan dampaknya sebelum konfirmasi.

### 4.2 Perangkat langsung

1. **Tambah perangkat** — tampilkan nama jaringan atau gateway aktif, tiga pilihan metode dan tautan pengaturan lanjutan. Jangan minta pengguna memahami ISAPI, CGI, codec atau path RTSP.
2. **Pilih perangkat** — tampilkan merek, model, IP dan penanda “Sudah ditambahkan”. Jika identitas belum jelas, minta konfirmasi merek. Jalur QR menampilkan SN tersamarkan dan metode yang tersedia sebelum meminta rahasia.
3. **Hubungkan** — minta kredensial sesuai tabel. Tampilkan “Lokal” atau “P2P melalui layanan vendor”. Perpindahan dari LAN ke P2P memerlukan pilihan pengguna. Jangan menjalankan keduanya bersamaan dengan password yang sama.
4. **Tinjau** — tampilkan lokasi, jumlah channel ditemukan, status video dan satu pratinjau substream. Beri opsi pilih channel untuk grid awal. Simpan seluruh inventaris recorder sesuai model data yang ada. Jangan membuka semua stream sekaligus.
5. **Simpan dan lihat** — simpan sekali lewat application layer. Buka satu kamera yang dipilih. Jika pratinjau sementara belum didukung, implementasikan sesi sementara tanpa menulis perangkat ke database. Saat batal, tutup sesi dan hapus data formulir sensitif.

Contoh pesan untuk pengguna saat kamera di cabang tidak dapat dijangkau:

> QR EZVIZ berhasil dibaca. Untuk melihat kamera ini tanpa token, gunakan jaringan kamera atau pilih gateway di lokasi tersebut.

> Recorder terhubung. Kami menemukan 16 channel. Video channel 1 belum tampil. Pilih channel lain atau periksa pengaturan video.

### 4.3 Kontrak akun yang diusulkan

Implementasikan kapabilitas bersama di `vms-application`, detail vendor di `vms-vendors`, penyimpanan metadata di `vms-storage` dan rahasia melalui fasilitas `vms-security` yang sesuai. Semua nama di bawah adalah usulan. Verifikasi tipe dan route yang ada sebelum menambah yang baru.

| Operasi | Tanggung jawab dan pengujian |
|---|---|
| `capabilities` | Kembalikan metode login, daftar perangkat, live lokal, live remote, sinkronisasi dan alasan keterbatasan secara terpisah. |
| `begin_link` / `resume_link` / `cancel_link` | Ikat transaksi singkat ke pengguna VMS, vendor, gateway dan lokasi. Tolak callback kedaluwarsa, salah sesi atau dipakai ulang. Gunakan state dan PKCE bila alur OAuth vendor mendukung. |
| `list_devices` / `list_channels` | Ambil semua halaman sesuai izin. Pertahankan ID vendor dan ID channel. Pemetaan ke perangkat lokal yang tidak pasti harus dikonfirmasi. |
| `preview` / `import_selected` | Validasi ulang izin lokasi dan hak kamera di server. Simpan hasil per item secara idempoten. Hindari duplikat setelah klik ganda atau koneksi putus. |
| `sync` / `refresh_session` / `unlink` | Gunakan pembaruan sesi yang didukung vendor. Hentikan retry pada penolakan atau pencabutan izin. Minta masuk ulang bila dibutuhkan. Jangan menghapus perangkat hanya karena satu halaman sinkronisasi gagal. |

- Simpan referensi akun berdasarkan vendor, wilayah dan ID akun stabil. Bedakan keanggotaan akun dari identitas kamera fisik. Jika kamera muncul di dua akun, simpan kedua sumber izin. Jangan memperluas hak pengguna VMS akibat penggabungan inventaris.
- Gunakan sesi VMS untuk web/PWA. Jangan menyimpan password vendor, OTP atau token vendor dalam localStorage, SQLite biasa, URL aplikasi, log atau cache service worker. Simpan rahasia sesi di penyimpanan aman host. Jika penyimpanan aman tidak tersedia, tawarkan sesi sementara.
- Izinkan hanya pengguna dengan hak kelola koneksi untuk menautkan atau melepas akun. Operator live view tidak memperoleh akses ke sesi vendor. Jika izin dicabut, hentikan stream terkait dan periksa kembali hak sebelum memulai sesi baru.
- Jangan menggunakan kunci aplikasi yang diambil dari klien vendor, cookie salinan, penonaktifan MFA atau jalur yang mensyaratkan proyek developer tersembunyi. Jika tidak tersedia jalur yang sesuai, dokumentasikan penghambat dan lanjutkan vendor lain.

### 4.4 Kontrak perangkat langsung

- Tambahkan fungsi murni di `vms-application` untuk mengembalikan metode yang tersedia beserta alasan jika tidak tersedia. Input mencakup vendor, metode awal, konteks desktop atau gateway, identitas hasil discovery dan kemampuan perangkat. Jangan masukkan password ke objek keputusan.
- Petakan hasil ke tipe vendor yang sudah ada. Pisahkan metode koneksi dari merek tampilan. Hindari crate baru dan perubahan skema SQLite kecuali ditemukan kebutuhan konkret.
- Bedakan status `discovered`, `authenticated`, `channels_found`, `first_frame` dan `saved`. Beberapa adapter live-only dapat melewati tahap daftar channel. Bukti video harus berasal dari frame yang berhasil didekode. Respons RTSP DESCRIBE saja belum cukup.
- Pertahankan syarat probe yang berlaku sebelum simpan. Bila probe berhasil tetapi preview gagal, izinkan simpan dengan peringatan eksplisit jika kebijakan aplikasi mengizinkan. Jangan menampilkan status live.
- Untuk duplikat, gunakan identitas perangkat stabil yang sudah diverifikasi dalam lingkup instalasi. Jika identitas lemah, tawarkan pemeriksaan manual. Jangan mengganti kredensial atau menggabungkan dua perangkat secara diam-diam.

## 5. Urutan implementasi per pull request

### PR 1 · P0 — Validasi empat akun dan kebijakan koneksi

- [ ] Buat matriks bukti per vendor untuk login, OTP, daftar perangkat, preview lokal, preview remote, pembaruan sesi dan pemutusan akun. Uji dengan akun milik penguji yang diizinkan. Catat wilayah dan prasyarat tanpa data identitas.
- [ ] Mulai eksperimen EZVIZ dan Imou dari contoh publik. Evaluasi Hik-Connect personal dan DMSS secara terpisah. Catat hasil “terbukti”, “terhambat” atau “belum diuji” untuk setiap kemampuan.
- [ ] Buat adapter simulasi untuk empat vendor agar implementasi UI tiga platform tetap berjalan ketika akun uji belum tersedia. Batasi simulasi pada lingkungan tes.

- [ ] Periksa instruksi repo, status working tree dan perubahan sejak commit acuan. Jalankan tes awal dan catat kegagalan bawaan.
- [ ] Telusuri pemetaan brand ke adapter di `device_rules.rs`, `device_wizard.rs`, `vms-vendors/src/probe.rs` serta jalur remote desktop di `apps/desktop/src/gateway.rs`.
- [ ] Implementasikan keputusan metode bersama. Tulis tes tabel untuk empat vendor × LAN, QR, SN manual, IP dan gateway, termasuk kondisi tidak didukung.
- [ ] Pastikan instalasi lama yang menyimpan token masih berfungsi. Jangan menghapus enum atau memigrasikan rahasia selama onboarding.

**Lulus jika** semua kombinasi menghasilkan metode yang valid atau alasan spesifik. Tidak ada jalur cepat yang meminta token, API domain, VPN atau akun developer.

### PR 2A · P0 — Akun bersama dan impor lintas platform

- [ ] Implementasikan kontrak akun 4.3, migrasi metadata yang kompatibel ke belakang, validasi hak akses dan tes pembatalan. Pisahkan konektor per vendor agar satu kegagalan tidak memblokir vendor lain.
- [ ] Hubungkan operasi yang sama ke desktop lokal, desktop remote dan gateway untuk web/PWA. Buat layar Hubungkan akun, daftar kamera, preview, ringkasan dan kelola akun sesuai 4.1.
- [ ] Aktifkan satu per satu konektor yang lulus validasi. Gunakan pengaturan terpisah per vendor untuk menonaktifkan konektor bermasalah tanpa memutus jalur LAN.

**Lulus jika** alur simulasi lengkap lolos di tiga platform, bukti nyata dipisahkan per vendor, dan akun kedua tidak mengganti sesi akun pertama. Rilis akun nyata tetap tunduk pada bagian 1.3.

### PR 2B · P0 — Desktop lokal sampai gambar tampil

- [ ] Sambungkan layar awal ke `discover_devices`. Gabungkan hasil SADP dan ONVIF yang identitasnya konsisten. Sediakan refresh, batal dan input IP jika multicast tidak menembus VLAN.
- [ ] Pilih adapter sebelum autentikasi. Gunakan jalur vendor untuk recorder agar daftar channel tetap tersedia. Tawarkan ONVIF atau RTSP sebagai pilihan kompatibilitas eksplisit.
- [ ] Gunakan `Root::next_gen` dan snapshot formulir untuk mengabaikan hasil terlambat. Batalkan preview jika alamat, vendor atau kredensial berubah.
- [ ] Tambahkan pratinjau satu channel memakai pipeline media yang tersedia. Tangani recorder dengan channel pertama offline. Pastikan koneksi LAN masih bekerja saat internet diputus.

**Lulus jika** pengguna dapat menemukan atau mengetik IP, melihat preview, memilih lokasi dan menyimpan tanpa menulis URL stream. Menekan Batal tidak menyisakan perangkat, rahasia persisten atau stream aktif.

### PR 3 · P0 — QR dan SN untuk empat merek

- [ ] Pakai ulang parser foto. Jika parser saat ini terikat ke enum cloud, pisahkan hasil pembacaan label dari keputusan transport. Jangan membuat objek cloud hanya karena QR dikenali.
- [ ] Dahua dan Imou memakai jalur P2P yang ada jika dipilih. Beri indikator tahapan sesi, autentikasi dan video. Sediakan pembatalan saat layanan tidak dapat dijangkau.
- [ ] Hikvision dan EZVIZ memakai SN untuk membantu pemilihan perangkat lokal. Bila SN tidak tersedia di hasil discovery, tampilkan daftar manual. Jangan meminta token sebagai langkah berikutnya.
- [ ] Uji QR buram, dua label dalam satu foto, vendor salah, SN diketik, safety code kosong dan password Imou yang berubah. Gunakan fixture sintetis.

**Lulus jika** setiap QR menghasilkan perangkat yang bisa ditinjau atau petunjuk yang dapat dilakukan. Tidak ada status palsu “terhubung” untuk hasil parsing saja.

### PR 4 · P0 — Web, mobile PWA dan gateway lintas lokasi

- [ ] Kerjakan bersamaan dengan PR 2B setelah kontrak PR 2A tersedia. Uji browser desktop, Android Chrome dan iOS Safari termasuk kembali dari alur verifikasi eksternal.
- [ ] Sediakan pemindai kamera di konteks HTTPS yang mendukungnya, pemilih file foto, serta input SN jika izin kamera ditolak. Pertahankan posisi daftar dan pilihan setelah kembali dari aplikasi lain. Jangan menyimpan rahasia dalam draft.

- [ ] Gunakan endpoint discovery yang ada. Pastikan pencarian dilakukan pada jaringan mesin gateway, termasuk ketika operator memakai desktop remote atau browser ponsel.
- [ ] Verifikasi otorisasi operasi discover, test dan add di server. Terapkan kebijakan metode yang sama. Jangan kirim password tersimpan kembali ke browser.
- [ ] Audit dukungan preview sementara di gateway sebelum menambah endpoint. Jika perlu, batasi sesi pada pengguna peminta, satu channel, masa berlaku pendek dan cleanup saat dialog ditutup.
- [ ] Proses foto QR di klien. Jangan mengunggah foto label ke server atau layanan eksternal. Sediakan SN manual saat browser tidak mendukung pemindaian.
- [ ] Dokumentasikan prasyarat jaringan melalui [REMOTE_ACCESS.md](https://github.com/kungfufafa/unified-vms/blob/387b6bd/docs/REMOTE_ACCESS.md). Uji dengan koneksi seluler dari luar LAN.

**Lulus jika** operator mengetahui lokasi yang dipindai, pengguna tanpa hak ditolak, dan satu perangkat cabang dapat ditambah melalui gateway HTTPS yang telah disiapkan tanpa VPN.

### PR 5 · P0 — Pemulihan, regresi dan bukti rilis

- [ ] Bedakan password salah, akun terkunci, perangkat offline, RTSP nonaktif, sertifikat berubah, video tidak kompatibel dan P2P tidak tersedia di `problem_text.rs` serta UI gateway.
- [ ] Pertahankan pengaman lockout. Jangan mencoba kredensial lain, port lain atau adapter lain setelah penolakan autentikasi. Untuk gangguan jaringan sementara, gunakan kebijakan reconnect dengan jeda bertambah yang dapat dibatalkan.
- [ ] Uji ulang Edit, Check, Remove, restart, penyimpanan rahasia OS dan rollback saat penyimpanan gagal. Pastikan log, audit, screenshot dan bundle diagnostik bebas dari QR, kode, password, token dan URL bertanda tangan.
- [ ] Perbarui README, INSTALL, COMPATIBILITY dan VERIFICATION. Pisahkan bukti unit, simulator, perangkat fisik dan batasan per client.

**Lulus jika** setiap klaim dukungan memiliki bukti yang sesuai. Jalur yang belum lulus uji nyata tetap berlabel eksperimental atau belum terverifikasi.

## 6. Rencana pengujian

Jalankan dari root workspace dengan prasyarat platform sesuai repo. Verifikasi nama package di Cargo.toml sebelum menggunakan filter. Perintah ini merupakan rencana verifikasi.

```bash
git status --short
git rev-parse HEAD
git diff --stat 387b6bd..HEAD
cargo metadata --locked --no-deps --format-version 1
cargo fmt --all -- --check
cargo test --locked -p vms-vendors
cargo test --locked -p vms-application
cargo test --locked --workspace
```

Tambahkan tes UI pada `apps/desktop/src/qa_tests.rs`, tes gateway pada `apps/gateway/src/tests.rs` dan skenario yang didukung `tools/vms-simulator`. Ikuti lint dan matriks OS di workflow repo. Catat tes yang tidak berjalan beserta sebabnya.

| ID | Skenario fisik | Bukti minimum |
|---|---|---|
| H1 | Hikvision NVR di LAN, ONVIF nonaktif, SADP tersedia | Recorder terpilih, jumlah channel cocok, satu frame tampil, restart berhasil |
| D1 | Dahua recorder di LAN tanpa internet | CGI dan RTSP berfungsi, daftar channel serta gambar tampil |
| D2 | Dahua SN dari jaringan seluler berbeda | Catat direct atau relay jika diketahui, frame pertama, live 5 menit dan reconnect |
| E1 | EZVIZ dengan RTSP aktif lalu nonaktif | Frame saat aktif, petunjuk sesuai saat nonaktif, tidak meminta token |
| E2 | EZVIZ dengan SDP bermasalah | Kegagalan media dibedakan dari autentikasi, diagnostik tersanitasi |
| I1 | Imou QR dan SN manual dari jaringan berbeda | Safety code dan password yang diganti diuji terpisah, frame tampil |
| I2 | Imou lokal dengan layanan lokal yang didukung | Live tanpa internet atau keterbatasan model dicatat eksplisit |
| G1 | Hikvision dan EZVIZ lewat gateway cabang HTTPS | Pemindaian pada LAN cabang dan video dari jaringan luar tanpa VPN |
| N1 | QR Hikvision atau EZVIZ di luar LAN tanpa gateway | Alasan dan tindakan berikutnya muncul sebelum permintaan rahasia |
| N2 | Salah password pada perangkat uji terkendali | Satu percobaan oleh pengguna, tanpa retry otomatis atau pergantian adapter |
| N3 | IP berubah, duplikat, batal saat probe, klik Simpan dua kali | Rahasia tidak dikirim ke alamat baru, tidak ada data ganda atau hasil lama |

### Uji akun dan kesetaraan platform

Jalankan setiap baris untuk **Hik-Connect, DMSS, EZVIZ dan Imou Life** di desktop lokal, web dan mobile PWA. Ulangi jalur gateway di desktop remote. Untuk metode yang belum tersedia, uji pesan alternatif dan tandai login nyata belum lulus.

| ID | Skenario | Hasil yang diharapkan |
|---|---|---|
| A1 | Akun existing valid, tanpa VPN dan tanpa proyek developer | Pemilih kamera menampilkan perangkat yang diizinkan tanpa input API key, domain API atau token |
| A2 | OTP kedaluwarsa, batal atau kembali dari aplikasi lain | Lokasi tetap, transaksi lama ditolak, tidak ada akun tertaut ganda |
| A3 | Akun kedua, perangkat dibagikan dan recorder multichannel | Akun pertama tetap aktif, hak akses terpisah, channel tidak hilang |
| A4 | Impor massal dengan offline, duplikat, kegagalan parsial dan retry | Ringkasan akurat, kamera sukses tidak ditambahkan dua kali |
| A5 | Daftar cloud berhasil tetapi media lokal tidak dapat dijangkau | UI menawarkan gateway atau bantuan sesuai perangkat tanpa status live palsu |
| A6 | Izin remote Imou mati lalu diaktifkan pemilik | Petunjuk izin dan retry eksplisit tanpa mengulang password secara otomatis |
| A7 | Sesi berakhir, izin dicabut, akun dilepas atau akses lokasi berubah | Sesi terkait dihentikan, stream yang kehilangan izin ditutup, koneksi independen tetap utuh |
| A8 | Akun ditautkan di web lalu dibuka di PWA dan desktop remote | Akses melalui gateway yang sama mengikuti peran VMS tanpa meminta login vendor baru |
| A9 | Kamera ponsel ditolak, galeri dipilih atau SN diketik | Ketiga jalur mempertahankan lokasi dan tidak menyimpan foto di server |
| A10 | Dua pengguna membuka transaksi login bersamaan | Callback tidak bisa dipertukarkan dan rahasia tidak muncul dalam log atau cache |

**Target UX akun usulan** • Untuk akun yang sudah tertaut, capai pemilihan kamera dalam maksimal tiga tindakan dari layar Tambah koneksi. Ukur waktu daftar pertama dan waktu hingga frame pertama secara terpisah. Catat durasi OTP pengguna terpisah dari latensi aplikasi.

**Target UX usulan** • Ukur 10 percobaan per kombinasi model dan metode yang siap diuji. Catat median dan jumlah berhasil. Target awal minimal 9 dari 10 berhasil, median dari klik Hubungkan ke gambar pertama ≤ 5 detik di LAN dan ≤ 15 detik untuk P2P pada jaringan stabil. Laporkan juga kegagalan dan timeout. Angka ini belum diukur.

Format bukti per run:

```text
Commit | OS dan client | Vendor/model | Firmware | Metode | Jaringan
Channel ditemukan/diharapkan | Waktu frame pertama | Live 5 menit
Reconnect | Restart | Hasil | Catatan kegagalan | Bukti tersanitasi
```

## 7. Batas rilis dan rollback

- [ ] Tidak ada kewajiban VPN, registrasi developer, token manual atau instalasi aplikasi vendor di komputer operator. Aktivasi awal kamera atau layanan lokal mungkin masih membutuhkan aplikasi vendor sesuai model.
- [ ] Setiap merek yang dilabeli terverifikasi memiliki setidaknya satu bukti perangkat nyata untuk **metode yang diklaim**. Keberhasilan LAN tidak membuktikan P2P.
- [ ] Rekaman, PTZ dan ekspor bergantung pada kemampuan adapter. Jangan menampilkan fitur tersebut hanya berdasarkan login berhasil.
- [ ] Rilis bertahap melalui pengaturan wizard baru yang dapat dikembalikan ke alur lama tanpa menghapus perangkat. Pertahankan pembacaan konfigurasi lama. Jika terjadi lockout, kebocoran rahasia atau salah tujuan koneksi, hentikan rollout dan pulihkan UI lama.
- [ ] Jika perangkat fisik belum tersedia, lanjutkan pekerjaan yang dapat diuji melalui fixture dan simulator. Catat jalur fisik sebagai belum diuji. Jangan meminta password, token atau foto label asli dalam issue atau pull request.

- [ ] Laporkan dua status terpisah per vendor dan platform, yaitu impor akun dan live view. Jangan menyatakan target login empat merek selesai selama masih ada baris terhambat atau belum diuji. Koneksi QR, SN atau LAN tidak menggantikan bukti login akun.

**Urutan eksekusi** • Selesaikan PR 1 dan PR 2A. Jalankan PR 2B, PR 3 dan PR 4 secara paralel sesuai dependensi. Tutup dengan PR 5. Pengujian dimulai pada setiap PR. Jika vendor belum mendukung login sesuai batasan, rilis metode lain yang terbukti dan pertahankan pekerjaan akun sebagai isu terbuka.

## 8. Referensi desain dan implementasi

Tautan mengarah ke alur yang didokumentasikan. Contoh web mencakup halaman perangkat, antarmuka recorder dan integrasi pihak ketiga. Ketiganya memiliki cakupan berbeda dari portal cloud konsumen.

| Vendor | Platform dan sumber | Alur yang diamati dari dokumentasi | Adaptasi untuk VMS |
|---|---|---|---|
| Hikvision | Web · [Halaman perangkat](https://www.hik-connect.com/views/terms/newHelp/helpAndroid/GUID-67E39F0B-E7CA-4549-836D-EB04C235990A.html) | Masuk lewat IP dengan akun perangkat, buka pengaturan jaringan dan Platform Access untuk memeriksa layanan Hik-Connect. | Sediakan bantuan konfigurasi per perangkat. Aktivasi cloud tidak perlu menjadi langkah koneksi LAN. |
| Hikvision | Desktop · [iVMS-4200](https://enpinfo.hikvision.com/hkwsen/unzip/20250731135836_47796_doc/iVMS-4200%20V3.13.1%20User%20Manual_20250725.PDF#page=21) | Device Management menampilkan daftar perangkat online. Pengguna bisa memilih perangkat terdeteksi atau memasukkan IP/domain. | Tabel IP, model, status dan aksi Tambahkan. Hindari formulir kosong bila IP sudah diketahui. |
| Hikvision | Mobile · [Hik-Connect Android](https://www.hik-connect.com/views/terms/helpAndroid/Hik%20Adding%20by%20Scanning%20QR%20Code.html) dan [manual mobile](https://enpinfo.hikvision.com/hkwsen/unzip/20261117155208_26438_doc/Hik-Connect%20Mobile%20Client_User%20Manual_V7.0.400_20261117.pdf#page=21) | Pindai QR, pilih gambar di galeri atau masukkan data secara manual. Pada jalur cloud tertentu diperlukan kode verifikasi. | Gunakan SN untuk menemukan kecocokan di LAN. Tampilkan “QR terbaca” sebelum uji akses. |
| Dahua | Web · [WebUI recorder untuk DB11](https://dahuawiki.com/Template%3ADB11_Add_to_Recorder_WebUI_New) | Recorder mencari perangkat di LAN melalui Camera → Registration → Device Search. Ada Manual Add jika pencarian gagal. | Di web VMS, gateway menjalankan pencarian. Contoh vendor ini spesifik untuk DB11 dan recorder. |
| Dahua | Desktop · [SmartPSS Lite](https://www.dahuawiki.com/SmartPSS_Lite/SmartPSS_Lite_P2P_Setup) | Periksa P2P online, pilih metode SN, isi username dan password perangkat, periksa status lalu buka Live View. | Tawarkan SN bagi perangkat kompatibel. Pisahkan status sesi dan frame video pertama. |
| Dahua | Mobile · [DMSS](https://dahuawiki.com/DMSS/Add_Dahua_Device_via_P2P) | Tombol tambah membuka pemindai. Pengguna bisa mengetik SN, kemudian mengisi password perangkat yang berbeda dari password akun DMSS. | Beri label “Password recorder/kamera”. Jangan meminta akun DMSS untuk alur langsung yang tidak memerlukannya. |
| EZVIZ | Web · [Home Assistant EZVIZ](https://www.home-assistant.io/integrations/ezviz/) | Integrasi mengambil data dari API EZVIZ. Stream RTSP lokal masih perlu akses IP kamera dari server Home Assistant. | Pisahkan daftar kamera dan keterjangkauan video. [FAQ portal lama](https://support.ezviz.com/faq/503) hanya menyebut IE, sehingga kurang relevan untuk browser modern. |
| EZVIZ | Desktop · [EZVIZ Studio](https://support.ezviz.com/faq/article/How-to-visit-the-Advanced-Settings-of-EZVIZ-Studio) | Panduan pengaturan lanjutan Windows mensyaratkan PC dan perangkat berada di LAN yang sama. | Letakkan pemeriksaan jaringan dan pengaturan teknis di bantuan lanjutan. Panduan ini tidak membuktikan login cloud bebas token di aplikasi lain. |
| EZVIZ | Mobile · [LAN Live View](https://support.ezviz.com/id-id/faq/article/How-to-use-LAN-Live-View) dan [input SN](https://support.ezviz.com/id-id/faq/article/How-to-add-device-via-SN) | Ada pintasan akses LAN dari layar login aplikasi. Form pemindai juga menyediakan input SN manual untuk penambahan perangkat. | Pisahkan tombol untuk pencarian lokal dari penautan akun. Tetap terapkan login dan hak akses VMS. |
| Imou | Web · [SDK web resmi](https://open.imoulife.com/book/03-guides/02.device-access/03.web.html) dan [UI komunitas Imou Life](https://github.com/home-assistant-plugins/imou-life) | SDK resmi memerlukan aplikasi dan kamera tertaut. UI komunitas memperlihatkan penambahan akun, pemilihan kamera dan pengisian password per perangkat. | Tiru alur pilih kamera. Hindari ketergantungan SDK pada rilis tanpa registrasi developer. Tidak ada bukti portal web konsumen universal dari sumber ini. |
| Imou | Desktop · [Imou Life PC](https://new.imoulife.com/id/support) dan [otorisasi klien lain](https://www.imou.com/en/isrc/39) | Pemilik masuk dengan akun yang terhubung ke kamera dan dapat memberi izin per perangkat untuk akses remote pihak ketiga. | Sediakan panduan izin saat akses ditolak. Belum ada dasar untuk menyamakan seluruh menu tambah kamera PC dengan mobile. |
| Imou | Mobile · [panduan kamera Eyeball](https://static-website.imou.com/0f434476-2657-43a0-b0b1-56b4fb935f2e.pdf#page=1) | Dari halaman perangkat, tekan tambah lalu pindai QR di kamera atau ketik SN. | Sediakan input manual di layar pemindai. Minta kode perangkat hanya untuk jalur yang memang memerlukannya. |

Untuk pola lintas merek, ikuti [wizard Agent DVR](https://www.ispyconnect.com/id/docs/agent/adding-cameras) untuk perpindahan dari pencarian otomatis ke input manual dan [Home Assistant ONVIF](https://www.home-assistant.io/integrations/onvif/) untuk daftar perangkat terdeteksi. Gunakan dokumentasi sebagai rujukan interaksi. Verifikasi dukungan aktual setiap adapter dengan matriks pengujian di atas.
