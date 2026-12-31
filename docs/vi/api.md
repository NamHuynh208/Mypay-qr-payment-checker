# API và webhook

## Một khoản thanh toán được xác nhận thế nào

### Khi đang chờ thanh toán

1. Kết nối ngân hàng trên dashboard. Với VietinBank, BIDV, OCB và Timo, bấm **Kết nối** để xác thực đăng nhập.
2. Backend của bạn gọi `GET /api/payment-requests/targets` và chọn một `gatewayName`.
3. Backend gửi `amount` và `gatewayName` tới `POST /api/payment-requests`, lưu `id` nhận được cùng đơn hàng và hiện ảnh `qrUrl` cho khách.
4. Khi yêu cầu chưa được trả, Mypay quét ngân hàng đó mỗi 5 giây theo mặc định. Nếu ngân hàng liên tục lỗi, khoảng nghỉ tăng dần tới 60 giây.
5. Backend đọc `GET /api/payment-requests/:id`. Trạng thái thành `success` khi có khoản chuyển khớp tất cả:
   - tài khoản nhận,
   - số tiền,
   - nội dung chuyển khoản,
   - thời gian không sớm hơn hai phút trước khi tạo yêu cầu. Nếu ngân hàng chỉ cho biết ngày thì tính cả ngày đó.

   Mỗi giao dịch chỉ thanh toán cho một yêu cầu.

Mọi lần gọi ở bước 2 đến 5 đều cần `Authorization: Bearer <GATEWAY_API_TOKEN>`. Chỉ gọi API từ backend và không bao giờ để lộ token này ra trình duyệt.

Mypay chuyển mọi giao dịch mới qua bộ lọc của webhook và bot, nên một thông báo có thể thuộc về đơn khác.

Yêu cầu hết hạn sau 15 phút (trạng thái thành `expired` và không đổi nữa). Nếu lúc đó Mypay đang hỏi dở ngân hàng thì yêu cầu chờ có kết quả đã, tối đa `PAYMENT_CHECK_TIMEOUT_SEC` (mặc định 30 giây). Tiền vào sau đó vẫn được báo qua webhook. Yêu cầu nằm trong bộ nhớ và mất khi Mypay khởi động lại. Mypay giữ tối đa 20.000 yêu cầu và trả 429 khi vượt quá, nên đừng để robot tạo đơn trên web của bạn. Số tiền hợp lệ từ `2,000` đến `9,999,999,999,999` VND.

### Quét liên tục

Mặc định mỗi gateway còn đọc lịch sử mỗi `repeat_interval_in_sec` (10 giây với ngân hàng thêm trên dashboard), nên khoản chuyển không có yêu cầu cũng được tìm thấy. Đổi tần suất hoặc tắt trong **Cài đặt** trên dashboard, hoặc bằng `GATEWAY_AUTO_CRON=false`. Ngân hàng đang cần bạn đăng nhập thì được để yên tới khi bạn đăng nhập.

### Khi web không gọi được vào Mypay

Web trên internet không gọi được vào Mypay trên máy cá nhân của bạn, nhưng Mypay gọi ra web thì được. Vì vậy hãy bỏ qua `POST /api/payment-requests`:

1. Web tự tạo mã cho đơn hàng, ví dụ `PAY7K2M9XQAB1`, và lưu cùng số tiền.
2. Web hiện ảnh QR có cả hai, dùng [mã BIN](banks.md#các-ngân-hàng-hỗ-trợ) và số tài khoản của bạn:

   ```text
   https://img.vietqr.io/image/970436-ACCOUNT_NUMBER-compact2.png?amount=50000&addInfo=PAY7K2M9XQAB1
   ```

3. Web chờ [webhook](#webhook), rồi tìm đơn theo mã và số tiền.

Giữ **Quét liên tục** bật trong **Cài đặt**, vì Mypay không biết lúc nào có đơn đang chờ. Trang **Webhook & API** trên dashboard có sẵn lời nhắn cho công cụ AI để làm hết các bước này, đã điền tài khoản của bạn.

## VietQR

`qrUrl` là một VietQR Quick Link:

```text
https://img.vietqr.io/image/<BANK_ID>-<ACCOUNT_NO>-qr_only.png
```

Khách phải chuyển đúng số tiền với đúng `description`. Muốn kiểm tra ngay, gọi `POST /api/payment-requests/:id/verify`. Các biến sau giới hạn tổng thời gian, khoảng nghỉ và số lần đọc của một lần xác nhận:

```dotenv
PAYMENT_CHECK_TIMEOUT_SEC=30
PAYMENT_CHECK_INTERVAL_SEC=15
PAYMENT_CHECK_MAX_ATTEMPTS=2
```

Nếu lần đọc đầu không thấy gì, Mypay chờ rồi đọc lại. Nếu chính ngân hàng bị lỗi, yêu cầu báo lỗi đó thay vì "không tìm thấy".

Mỗi lần `verify` ghi một dòng `PaymentCheck` vào nhật ký, gồm gateway, lần thử, số giao dịch đã đọc và có khớp hay không. Quét nhanh chỉ ghi khi có khoản khớp. Dòng này không bao giờ chứa mật khẩu, token hay nội dung chuyển khoản.

## API

Các địa chỉ này cần `Authorization: Bearer <GATEWAY_API_TOKEN>`, thiếu thì trả 401. Lỗi có dạng `{"message": "..."}`.

### Thanh toán

| Phương thức | Địa chỉ                         | Công dụng                                  |
| ------ | ---------------------------------- | ------------------------------------------ |
| `GET`  | `/payments`                        | Các giao dịch đã lưu, tối đa 500.          |
| `GET`  | `/api/payment-requests/targets`    | Các tài khoản nhận được tiền qua VietQR.   |
| `POST` | `/api/payment-requests`            | Tạo yêu cầu thanh toán.                    |
| `GET`  | `/api/payment-requests/:id`        | Đọc trạng thái một yêu cầu.                |
| `POST` | `/api/payment-requests/:id/verify` | Đọc lịch sử ngân hàng và kiểm tra yêu cầu. |

```bash
curl -X POST http://localhost:3001/api/payment-requests \
  -H "Authorization: Bearer $GATEWAY_API_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"amount":50000,"gatewayName":"mb_bank_1"}'
```

### Gateway

Tạm dừng quét một gateway trong số giây cho trước:

```bash
curl -H "Authorization: Bearer $GATEWAY_API_TOKEN" \
  'http://localhost:3001/gateways/stop-gate?name=mb_bank_1&time_in_sec=600'
```

Lệnh này chỉ ảnh hưởng việc quét liên tục; các lần kiểm tra theo yêu cầu vẫn gọi ngân hàng. Hết giờ tạm dừng, gateway đó được quét lại kể cả khi `GATEWAY_AUTO_CRON=false`. Lần tạm dừng mới thay cho lần đang chạy.

Quét một gateway ngay:

```bash
curl -X POST -H "Authorization: Bearer $GATEWAY_API_TOKEN" \
  -H 'Content-Type: application/json' -d '{"name":"mb_bank_1"}' \
  http://localhost:3001/gateways/scan
```

Kết quả là `{"payments":[...]}`, 400 nếu thiếu tên, 404 nếu không có gateway đó, hoặc 429 kèm `retryAfterSeconds` nếu gọi lại trong vòng 15 giây, kể cả sau khi bị lỗi. Lệnh này chỉ trả về danh sách: không lưu gì và không gửi webhook.

## Webhook

![Trang Webhook & API](../images/webhooks.vi.png)

Thêm webhook trên dashboard hoặc trong `config/config.yml`:

```yml
webhooks:
  local_webhook:
    url: 'http://localhost:4000/api/payment/callback'
    token: 'local-webhook-token'
    conditions:
      content_regex: '.*'
      account_regex: '.*'
```

Webhook chỉ nhận giao dịch khớp cả hai regex. Nếu regex viết sai, Mypay không khởi động và ghi rõ regex đó trong log. Mypay gửi JSON này trong một yêu cầu `POST`:

```json
{
  "token": "local-webhook-token",
  "payment": {
    "transaction_id": "mbbank-FT26163080804748",
    "amount": 50000,
    "content": "PAYABC234XYZ",
    "date": "2026-06-12T12:00:00.000Z",
    "gate": "MBBANK",
    "account_receiver": "0123456789"
  }
}
```

Các lần gửi được lưu trong `config/mypay.db` và thử lại tới khi server của bạn trả về mã 2xx: 9 lần trong khoảng một ngày, giãn cách tăng dần từ 1 phút tới 12 giờ. Mypay không đi theo chuyển hướng, nên hãy nhập địa chỉ cuối cùng. Ngoài mạng nội bộ, hãy dùng `https://` vì token nằm trong yêu cầu. Hãy kiểm tra `token`, và bỏ qua `transaction_id` đã xử lý. Nếu ngân hàng dùng lại một mã tham chiếu cho giao dịch khác, Mypay thêm ngày và số tiền vào mã (`...#20261225-50000`) để mã không bị trùng. [AGENTS.md](../../AGENTS.md#webhook) có đủ quy tắc để nhận webhook an toàn.

### Thử webhook trên máy của bạn

Server Node.js nhỏ này in ra mọi webhook nhận được. Chỉ dùng để thử trên máy.

```bash
node -e "
const http = require('http');
http.createServer((req, res) => {
  let body = '';
  req.on('data', (data) => body += data);
  req.on('end', () => {
    console.log('WEBHOOK:', body);
    res.writeHead(200);
    res.end('OK');
  });
}).listen(4000, '0.0.0.0', () => console.log('Listening on port 4000'));
"
```

Để nó chạy và kiểm tra từ cửa sổ lệnh thứ hai:

```bash
curl -i -X POST http://localhost:4000/api/payment/callback \
  -H 'Content-Type: application/json' \
  -d '{"token":"local-webhook-token","payment":{"amount":20000,"content":"PAYTEST"}}'
```

Cửa sổ thứ nhất sẽ in ra:

```text
WEBHOOK: {"token":"local-webhook-token","payment":{"amount":20000,"content":"PAYTEST"}}
```

Địa chỉ webhook đúng tùy vào nơi mỗi bên chạy:

| Mypay chạy    | Nơi nhận chạy                  | Địa chỉ                                             |
| ------------- | ------------------------------ | --------------------------------------------------- |
| Trên máy      | Trên máy                       | `http://localhost:4000/...`                         |
| Trong Docker  | Trên máy                       | `http://host.docker.internal:4000/...`              |
| Trong Docker  | Cùng dự án Compose             | `http://<tên dịch vụ>:4000/...`                     |

Bên trong container, `localhost` là chính container đó. Các file Compose trong repo này đã khai báo sẵn `host.docker.internal` trên Linux. Sau khi sửa `config/config.yml`, chạy `docker compose restart app` (Docker) hoặc `./mypay install` (ứng dụng).

Token cần ít nhất 16 ký tự; nút **Tạo** trên dashboard sinh sẵn một token. Token ngắn hơn từ bản cũ vẫn dùng được, nhưng nên thay, vì ai cũng có thể thử token ở `/api/public/check`. Khi chuyển webhook sang máy chủ hoặc cổng khác, hãy nhập cả token mới.

## Nút "Đã thanh toán"

`POST /api/public/check` cho backend của bạn hỏi xem một đơn đã được trả chưa. Có hai lớp bảo vệ:

- Mypay: `Authorization: Bearer <token của webhook>`. Câu trả lời chỉ xét các giao dịch khớp `content_regex` và `account_regex` của webhook đó.
- Cloudflare Access, nếu bạn dùng: một ứng dụng riêng cho `/api/public` với chính sách Service Auth và service token cho bên bán (header `CF-Access-Client-Id` và `CF-Access-Client-Secret`). Token đó không mở được dashboard, API quản trị hay `/mcp`.

```bash
curl -X POST http://localhost:3001/api/public/check \
  -H "Authorization: Bearer $WEBHOOK_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"content":"PAY7K2M9XQAB","amount":50000}'
```

Mã đơn cần ít nhất 6 chữ cái hoặc chữ số. `DH1234` không bị nhầm với `DH12345`, nhưng vẫn nên đặt mọi mã dài bằng nhau, để không mã nào nằm trong mã khác. Giao dịch đã thanh toán cho một mã sẽ không được tính cho mã khác. Mypay tìm mã này trong nội dung đã chuẩn hóa của các khoản chuyển trong 24 giờ qua có đúng số tiền. Kết quả được dùng lại trong 10 giây. Sau mỗi lần gọi, Mypay quét thêm 5 phút (mặc định mỗi 5 giây), nên khoản chuyển tới muộn hơn vẫn kích hoạt webhook.

Câu trả lời là `{"paid": true, "payment": {...}}` hoặc `{"paid": false, "payment": null}`; 401 nếu sai token, 400 nếu dữ liệu không hợp lệ, 503 nếu không đọc được ngân hàng. Nếu dùng Cloudflare Access, `scripts/test-public-check.ps1` thử cả hai lớp mà không hiện token ra màn hình.
