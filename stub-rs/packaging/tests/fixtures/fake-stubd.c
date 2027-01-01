/*
 * 假桩：一个**真 ELF**，用来测「换掉正在跑的可执行文件」这一条（2027-01-01 原地升级）。
 *
 *   cc -DFAKE_VER='"0.0.1"' -o stubd packaging/tests/fixtures/fake-stubd.c
 *
 * 为什么要用真二进制，而不是 #!/bin/sh 的假桩：正在运行的**脚本**换掉毫无风险（内核按需
 * 读文件），正在运行的**可执行文件**换掉会撞上 ETXTBSY（不能写）、但**可以改名**。
 * install.sh 的 --in-place 就是靠这个差别做事：旧的那份 rename 成 `.old`，新的以同目录
 * rename 顶回原位。用脚本测只能测到参数对不对，测不到这套内核语义 —— 而这套语义才是
 * 「按原路径拉起来的看门狗第二天会不会拉起新版本」的依据。
 *
 * 行为：
 *   --config <path>     必填；配置读不到 / 没有 link_secret 就报错退出（与真桩一致的方向）
 *   --print-paths       打印 `stubd <版本>` 与配置路径后退出（安装器换文件前的校验）
 *   不给 --print-paths  常驻（模拟连着隧道的桩），收到 SIGTERM 就走
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#ifndef FAKE_VER
#define FAKE_VER "0.0.0"
#endif

int main(int argc, char **argv) {
    const char *cfg = NULL;
    int print_paths = 0;
    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--config") == 0 && i + 1 < argc) {
            cfg = argv[++i];
        } else if (strcmp(argv[i], "--print-paths") == 0) {
            print_paths = 1;
        }
    }
    if (!cfg) {
        fprintf(stderr, "fake-stubd: 缺 --config\n");
        return 2;
    }
    FILE *f = fopen(cfg, "r");
    if (!f) {
        fprintf(stderr, "fake-stubd: 配置文件不存在 %s\n", cfg);
        return 1;
    }
    char line[4096];
    int have_secret = 0;
    while (fgets(line, sizeof line, f)) {
        if (strstr(line, "link_secret")) have_secret = 1;
    }
    fclose(f);
    if (!have_secret) {
        fprintf(stderr, "fake-stubd: 配置里没有 link_secret\n");
        return 1;
    }
    printf("stubd %s\n  配置: %s\n", FAKE_VER, cfg);
    if (print_paths) return 0;
    printf("fake-stubd: 常驻中\n");
    fflush(stdout);
    for (;;) sleep(1);
}
