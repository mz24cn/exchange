# release job 诊断 run=49718096328 attempt=1
```
$ uname/rs
Linux ip-10-0-138-246 7.0.0-1018-aws #19-Ubuntu SMP PREEMPT Tue Nov 10 20:30:58 UTC 2026 x86_64 GNU/Linux

$ gh --version
gh version 2.106.0 (2026-11-25)
https://github.com/cli/cli/releases/tag/v2.106.0
$ find $GITHUB_WORKSPACE/out（artifact 解下来的结构）
/home/runner/work/exchange/exchange/out
/home/runner/work/exchange/exchange/out/stubd-macos
/home/runner/work/exchange/exchange/out/stubd-macos/0.1.10
/home/runner/work/exchange/exchange/out/stubd-macos/0.1.10/MANIFEST.json
/home/runner/work/exchange/exchange/out/stubd-macos/0.1.10/VERSION
/home/runner/work/exchange/exchange/out/stubd-macos/0.1.10/SHA256SUMS.txt
/home/runner/work/exchange/exchange/out/stubd-macos/0.1.10/stubd-0.1.10-macos-arm64.tar.gz
/home/runner/work/exchange/exchange/out/stubd-macos/0.1.10/stubd-0.1.10-macos-x86_64.tar.gz
/home/runner/work/exchange/exchange/out/stubd-linux
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.10
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.10/MANIFEST.json
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.10/VERSION
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.10/stubd-0.1.10-windows-x86_64.zip
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.10/SHA256SUMS.txt
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.10/stubd-0.1.10-linux-x86_64.tar.gz
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.10/stubd-0.1.10-linux-arm64.tar.gz
$ 待上传清单 /tmp/files.txt
out/stubd-linux/0.1.10/stubd-0.1.10-linux-arm64.tar.gz
out/stubd-linux/0.1.10/stubd-0.1.10-linux-x86_64.tar.gz
out/stubd-linux/0.1.10/stubd-0.1.10-windows-x86_64.zip
out/stubd-macos/0.1.10/stubd-0.1.10-macos-arm64.tar.gz
out/stubd-macos/0.1.10/stubd-0.1.10-macos-x86_64.tar.gz
$ gh stderr
```
