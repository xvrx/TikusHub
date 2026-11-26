# Kisah di Balik TikusHub: Bertahan Hidup di Era Laptop Kantor Spek Pas-Pasan

## Bab 1: Tab Browser 500 MB Melawan Laptop Kantor

Pukul 10.15 pagi di hari kerja. Laptop inventaris kantor Anda — perangkat tipis yang prosesornya mudah panas dan sudah terbebani berbagai agen keamanan, VPN perusahaan, serta layanan pemantauan IT — sedang berjuang keras hanya untuk tetap bernapas.

Padahal yang Anda buka hanyalah kebutuhan kerja sehari-hari yang mustahil dihindari:
- Dua berkas **Excel** berukuran lumayan besar dengan banyak rumus,
- **Microsoft Teams** yang diam-diam memakan ratusan megabyte RAM,
- **YouTube** atau video referensi teknis di latar belakang, dan
- Browser modern berbasis Chromium yang **satu tab-nya saja bisa dengan santainya memakan 350 hingga 500 MB RAM**.

Begitu membuka sepuluh tab, penggunaan RAM langsung menyentuh 96%. Kipas laptop berbunyi seperti mesin jet, guliran halaman patah-patah, dan berpindah kembali ke Excel membuat layar membeku beberapa detik karena Windows sibuk memindahkan memori ke disk.

Perangkat kerasnya terbatas, aplikasi modern makin boros memori, tetapi semuanya tetap wajib dibuka demi menyelesaikan pekerjaan.

---

## Bab 2: Solusi Dua Perangkat — Dan Masalah Baru yang Muncul

Cepat atau lambat, banyak pekerja menemukan jalan keluar paling masuk akal: **membagi beban ke dua perangkat**.

Biarkan laptop kantor fokus menjalankan aplikasi kerja inti (Excel, VPN, portal internal), sementara tab browser yang boros RAM, dokumentasi, YouTube, catatan, atau pekerjaan paralel dipindahkan ke laptop kedua atau PC pribadi tepat di sebelahnya.

Di atas kertas, produktivitas langsung naik dua kali lipat. Namun di meja kerja nyata, muncul dua gangguan yang pelan-pelan menguras kesabaran:

1. **Senam Tangan di Meja:** Terus-menerus berpindah antara dua keyboard dan dua mouse, salah mengetik di perangkat yang keliru, dan repot menyalin teks atau tautan karena clipboard tidak saling terhubung.
2. **Memindahkan Berkas Sejauh 20 Sentimeter Terasa Seperti Mengirim ke Luar Negeri:**
   Bayangkan Anda perlu memindahkan berkas Excel, dataset, atau rekaman layar 150 MB dari Laptop A ke Laptop B yang duduk persis di sebelah Anda di jaringan lokal yang sama.
   - Mau pakai **Windows SMB / File Sharing**? Di jaringan kantor yang ketat, **port SMB (445) hampir selalu diblokir**.
   - Kalaupun tidak diblokir, **Windows kerap memperlakukan pengguna seolah tidak mampu mengatur jaringan sendiri**: pengaturan berbagi berkas disembunyikan di balik berlapis-lapis menu *Public vs. Private Network*, jendela kredensial yang menolak kata sandi yang benar, hingga aturan firewall yang diam-diam memblokir koneksi lokal.
   - Akhirnya menyerah dan unggah ke **Microsoft SharePoint atau OneDrive**? Hasilnya: menunggu berlama-lama proses unggah yang super lambat, konflik sinkronisasi, lalu mengunduhnya lagi lewat internet — padahal kedua laptop hanya berjarak sejengkal.

---

## Bab 3: Hadirnya TikusHub

**TikusHub** lahir dari kebutuhan nyata tersebut: sebuah alat portabel tanpa instalasi yang dibangun dengan **Rust + Tauri** untuk menyatukan dua (atau lebih) komputer menjadi satu meja kerja yang mulus — tanpa perlu izin instalasi aplikasi dan tanpa drama berbagi berkas bawaan Windows.

### Mengapa TikusHub Nyaman untuk Kerja Harian

- **Benar-Benar Portabel (Satu `.exe`, Tanpa Instalasi):**
  Tidak butuh installer, tidak mengotori registry, dan tidak repot membawa berkas DLL terpisah (`WebView2Loader.dll` sudah tertanam langsung di dalam aplikasi). Cukup salin `tikusHub.exe` ke folder mana saja atau flashdisk — seluruh pengaturan tersimpan di `tikushub.config.json` tepat di sebelahnya.
- **Berbagi Mouse & Keyboard Mulus lewat UDP (Dengan Cadangan TCP):**
  Arahkan kursor melewati tepi layar Host, dan kendali mouse sekaligus keyboard langsung berpindah seketika ke perangkat kedua. Protokol UDP menjaga latensi tetap serendah mungkin; jika jaringan memblokir UDP, Klien cukup beralih ke mode **TCP** atau **Otomatis** pada port yang sama (`24800`).
- **Tata Letak Visual & Profil Mouse per Klien:**
  Seret kotak layar klien di kanvas **Tata Letak Layar** untuk menentukan tepi aktif dan **Sudut Mati** (agar mengklik tombol silang `X` jendela tidak tidak sengaja melempar kursor ke layar sebelah). Atur sensitivitas, akselerasi, kehalusan, dan kecepatan gulir untuk tiap klien secara langsung agar monitor 4K dan laptop 1080p terasa sama nyamannya.
- **Sinkronisasi Clipboard Anti-Basi:**
  Salin di satu komputer, tempel di komputer sebelah. TikusHub memantau nomor urutan clipboard bawaan Windows (`GetClipboardSequenceNumber`) dengan mekanisme ulang otomatis sehingga teks terbaru selalu terkirim tanpa tertimpa teks lama.
- **Fitur Tetap Menyala (*Keep Awake*) untuk Klien:**
  Tidak ada lagi kejadian kursor "hilang" karena layar klien tertidur atau terkunci saat sedang tidak disentuh. Klien menjaga layar tetap menyala selama terhubung dan otomatis membangunkan serta memunculkan kursor saat kendali masuk.
- **Jembatan Transfer Berkas TCP Bawaan (Tanpa SMB, Tanpa SharePoint):**
  Perlu kirim berkas melintasi meja? Cukup **klik kanan klien yang aktif** di Host (atau klik **Kirim Berkas ke Host** di Klien), pilih berkasnya, dan berkas langsung dialirkan melalui TCP jaringan lokal per potongan 64 KB dengan indikator kecepatan (`MB/s`) serta verifikasi integritas **SHA-256**. Berkas tersimpan rapi di `Downloads\tikusHub` — cepat, langsung, tanpa batasan cloud, dan tanpa pusing pengaturan SMB Windows.
- **Aman & Praktis:**
  - Tekan **`Ctrl+Alt+Home`** (*Darurat*) kapan saja untuk menarik paksa kendali kembali ke Host.
  - Tekan **`ScrollLock`** (*Kunci*) untuk mengunci kursor agar tetap berada di layar aktif saat bekerja di dekat tepi layar.
  - Aktifkan **Tray Startup** agar aplikasi langsung berjalan otomatis di system tray saat Windows menyala dengan konfigurasi terakhir.
  - Mendukung antarmuka **Bahasa Indonesia** dan **English**, serta kustomisasi merek/tema/ikon melalui `brand.json` dan `brand-icon.png`.

---

## Mulai Cepat

1. **Di perangkat utama (Host):**
   - Jalankan `tikusHub.exe`, pilih mode **Host**, atur kata sandi jika perlu, lalu klik **+ Tambah Klien** dan masukkan IP atau nama komputer kedua (atau `*` untuk jaringan lokal tepercaya).
   - Seret kotak klien di kanvas **Tata Letak Layar** hingga menempel di sisi layar Host dan garis batas cyan menyala.
   - Klik **Daftar Firewall** (jika diperlukan oleh Windows Firewall), lalu klik **Mulai Server**.
2. **Di perangkat kedua (Klien):**
   - Jalankan `tikusHub.exe`, pindah ke mode **Klien**, masukkan IP Host dan port (`24800`), pilih protokol **UDP** (atau **Otomatis**), lalu klik **Hubungkan**.
   - Geser mouse melewati tepi layar — dua komputer kini terasa seperti satu perangkat.
