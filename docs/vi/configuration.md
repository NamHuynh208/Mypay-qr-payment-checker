# Cấu hình

Ở lần chạy đầu, Mypay tạo `config/mypay.env` gồm mật khẩu dashboard, token API và công tắc giả lập. Phần lớn mọi người chỉ cần sửa file này rồi chạy `docker compose restart app` (Docker) hoặc `./mypay install` (ứng dụng).

Thứ tự ưu tiên: biến môi trường có sẵn, rồi `.env`, rồi `config/mypay.env`. Đặt các biến khác vào file `.env` trong thư mục `mypay`, rồi chạy `docker compose up -d` (Docker) hoặc `./mypay install` (ứng dụng).

Ngân hàng, webhook, bot và proxy được cài trong `config/config.yml` hoặc trên dashboard. Xem [Ngân hàng](banks.md), [API và webhook](api.md#webhook) và [Thông báo](bots.md).

| Biến                             | Mặc định            | Ý nghĩa |
| -------------------------------- | ------------------- | ------- |
| `PORT`                           | `3001`              | Cổng HTTP của Mypay. |
| `MYPAY_HOST`                     | `127.0.0.1`         | Địa chỉ IPv4 để nghe. `0.0.0.0` cho máy khác kết nối mà không mã hóa, nên giữ mặc định trừ khi một proxy trên máy khác cần đến. Image Docker đặt `0.0.0.0` và `docker-compose.yml` giới hạn lại trong máy này. |
| `GATEWAY_API_TOKEN`              | Tự tạo              | Token ít nhất 32 ký tự cho `/payments`, `/api/payment-requests` và `/gateways/*`. |
| `ADMIN_PASSWORD`                 | Tự tạo              | Mật khẩu dashboard, ít nhất 12 ký tự. Bị bỏ qua khi đã cấu hình Cloudflare Access. |
| `SIMULATOR`                      | `false`             | `true` thêm ngân hàng giả `test_bank`. Không bao giờ bật khi bán hàng thật. Công tắc trong **Cài đặt** trên dashboard được ưu tiên hơn. |
| `KEEP_AWAKE`                     | `true`              | Windows và macOS sau khi chạy `mypay install`: giữ cho máy không tự ngủ. |
| `GATEWAY_PRELOGIN`               | `true`              | Đăng nhập ngân hàng ngay khi Mypay khởi động. |
| `GATEWAY_AUTO_CRON`              | `true`              | Đọc lịch sử giao dịch liên tục, không chỉ khi đang chờ thanh toán. Lựa chọn trong **Cài đặt** trên dashboard được ưu tiên hơn. |
| `PAYMENT_FAST_SCAN_INTERVAL_SEC` | `5`                 | Khi một yêu cầu chưa được trả và chưa hết hạn (15 phút), quét ngân hàng của nó mỗi N giây, từ 3 đến 60. `0` là tắt. Lựa chọn trong **Cài đặt** trên dashboard được ưu tiên hơn. |
| `PAYMENT_CHECK_TIMEOUT_SEC`      | `30`                | Tổng thời gian cho một lần xác nhận. |
| `PAYMENT_CHECK_INTERVAL_SEC`     | `15`                | Thời gian cho mỗi lần kiểm tra, gồm cả lúc nghỉ trước lần sau. |
| `PAYMENT_CHECK_MAX_ATTEMPTS`     | `2`                 | Số lần đọc lịch sử tối đa trong một lần xác nhận. |
| `CAPTCHA_API_BASE_URL`           | Chưa đặt            | Địa chỉ dịch vụ giải captcha cho MB Bank và ACB (`POST {url}/resolver`). Không có thì bạn tự nhập captcha trên dashboard. Với Docker, đặt `CAPTCHA_API_BASE_URL_DOCKER` trong `.env`; nếu dịch vụ chạy cùng máy, dùng `http://host.docker.internal:<port>`. Captcha của Vietcombank được đọc ngay trên máy. |
| `CHROME_PATH`                    | Tự tìm              | Đường dẫn tới Chrome, Chromium hoặc Edge cho MB Bank, ACB và Techcombank. |
| `CHROME_SANDBOX`                 | `true`              | `false` chạy Chromium trên Linux không có sandbox. Image Docker tự đặt giá trị này ở nơi không dùng được sandbox. |
| `TECHCOMBANK_HEADLESS`           | `false`             | `true` ẩn trình duyệt Techcombank (Docker đặt `true`). `false` mở cửa sổ trình duyệt và chỉ chạy được ngoài Docker. |
| `TECHCOMBANK_LOGIN_TIMEOUT_MS`   | `300000`            | Thời gian chờ bạn duyệt đăng nhập Techcombank, tính bằng mili giây. Phía ngân hàng tự hủy yêu cầu sau khoảng 2 phút. |
| `ACB_MANUAL_LOGIN`               | `false`             | Mở trình duyệt ACB để tự xác thực. Cần có màn hình và chỉ chạy được ngoài Docker. |
| `SERVICE_DOMAIN`                 | Chưa đặt            | Tên miền HTTPS để Telegram gọi tới. Không đặt thì bot tự hỏi Telegram (polling). |
| `PAYMENT_CONFIG_PATH`            | `config/config.yml` | Đường dẫn file cài đặt YAML. `mypay.db` và `mypay.env` nằm cùng thư mục. |
| `MYPAY_KEY_FILE`                 | Tùy hệ điều hành    | File chứa khóa của [mật khẩu đã mã hóa](installation.md#mật-khẩu-được-mã-hóa). Chưa có thì Mypay tự tạo. |
| `CF_ACCESS_TEAM_DOMAIN`          | Trống               | Tên miền nhóm của Cloudflare Access, ví dụ `your-team.cloudflareaccess.com`. |
| `CF_ACCESS_AUD`                  | Trống               | Mã Application Audience (AUD) của ứng dụng Access. |
| `ADMIN_AUTH_DISABLED`            | `false`             | `true` bỏ đăng nhập dashboard. Chỉ dùng trên máy cá nhân, không bao giờ trên server công khai. Khi đó dashboard chỉ mở được qua `localhost`, địa chỉ IP, `SERVICE_DOMAIN` hoặc tên có trong `ADMIN_ALLOWED_HOSTS`. |
| `ADMIN_ALLOWED_HOSTS`            | Trống               | Những tên trong mạng nhà được mở dashboard khi `ADMIN_AUTH_DISABLED=true`, cách nhau bằng dấu phẩy, ví dụ `my-pc,nas.lan`. Bắt đầu bằng dấu chấm là cho mọi tên có đuôi đó (`.local`). |

Từ bản 0.2, giao dịch và hàng đợi gửi được lưu trong `config/mypay.db` (SQLite). Mypay bỏ qua `REDIS_HOST`, `REDIS_PORT`, `REDIS_PASSWORD`, `DISABLE_SYNC_REDIS` và `VCB_SIDECAR_URL` nếu chúng còn trong `.env` cũ.
