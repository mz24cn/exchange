# 只给测试用的自签证书（ECDSA P-256，SAN=localhost/127.0.0.1，有效期到 2126）
# 私钥故意一起提交：它只签这张假证书，任何真实服务都不该用它。
# 重新生成：
#   openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 \
#     -keyout engine-localhost.key -out engine-localhost.crt -days 36500 -nodes \
#     -subj /CN=localhost -addext 'subjectAltName=DNS:localhost,IP:127.0.0.1' \
#     -addext 'basicConstraints=critical,CA:TRUE' -addext 'keyUsage=critical,keyCertSign,digitalSignature'
