// LD_PRELOAD shim that makes a loop device answer nvme-cli and hdparm like a drive.
//
// The real tools parse their own arguments and print their own output. Only the
// ioctl that would reach the kernel is answered here, from a small state file.
// EMU_* variables pick the drive's features and failures, see run.sh.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/nvme_ioctl.h>
#include <scsi/sg.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

enum { IDLE, RUNNING, DONE, FAILED };
struct state {
    int sanitize, polls_left, password, prepared;
    char fill;
} st;

static int env(const char *name) {
    const char *v = getenv(name);
    return v ? (int)strtol(v, NULL, 0) : 0;
}

static void load(void) {
    memset(&st, 0, sizeof st);
    FILE *f = fopen(getenv("EMU_STATE"), "rb");
    if (f) {
        if (fread(&st, sizeof st, 1, f) != 1) memset(&st, 0, sizeof st);
        fclose(f);
    }
}

static void save(void) {
    FILE *f = fopen(getenv("EMU_STATE"), "wb");
    fwrite(&st, sizeof st, 1, f);
    fclose(f);
}

static void note(const char *what) {
    FILE *f = fopen(getenv("EMU_LOG"), "a");
    fprintf(f, "%s\n", what);
    fclose(f);
}

// EMU_LIES makes a drive that reports success and erases nothing.
// 'R' stands for the random-looking data a crypto erase leaves.
static void erase_media(int fd, char fill) {
    if (env("EMU_LIES")) return;
    char path[64], buf[65536];
    snprintf(path, sizeof path, "/proc/self/fd/%d", fd);
    int out = open(path, O_WRONLY), rnd = open("/dev/urandom", O_RDONLY);
    memset(buf, fill, sizeof buf);
    for (;;) {
        if (fill == 'R' && read(rnd, buf, sizeof buf) < 0) abort();
        if (write(out, buf, sizeof buf) <= 0) break;
    }
    fsync(out);
    close(out);
    close(rnd);
    note("media erased");
}

static void start(char fill) {
    st.sanitize = RUNNING;
    st.polls_left = 1;
    st.fill = fill;
}

// Called on each status read, so the erase finishes only while someone polls.
static void advance(int fd) {
    if (st.sanitize != RUNNING || st.polls_left-- > 0) return;
    if (env("EMU_SANITIZE_FAILS")) {
        st.sanitize = FAILED;
    } else {
        erase_media(fd, st.fill);
        st.sanitize = DONE;
    }
}

static int nvme(int fd, uint8_t opcode, uint32_t cdw10, uint8_t *data, uint32_t len) {
    if (opcode == 0x06) { // identify
        memset(data, 0, len);
        uint8_t cns = cdw10 & 0xff;
        if (cns == 0x01) {
            uint32_t sanicap = env("EMU_SANICAP");
            memcpy(data + 328, &sanicap, 4);
            return 0;
        }
        if (cns == 0x02 || cns == 0x10) { // active or allocated namespaces
            for (uint32_t i = 0; i < (uint32_t)env("EMU_NAMESPACES"); i++)
                ((uint32_t *)data)[i] = i + 1;
            return 0;
        }
        return 0x4002; // invalid field, do not retry
    }
    if (opcode == 0x84) { // sanitize
        switch (cdw10 & 7) {
        case 1:
            note("nvme exit failure mode");
            st.sanitize = IDLE;
            return 0;
        case 2:
            note("nvme sanitize block");
            start((char)0xff);
            return 0;
        case 4:
            note("nvme sanitize crypto");
            start('R');
            return 0;
        }
        return 0x4002;
    }
    if (opcode == 0x02 && (cdw10 & 0xff) == 0x81) { // sanitize status log
        static const uint16_t sstat[] = {0, 2, 0x101, 3};
        advance(fd);
        memset(data, 0, len);
        uint16_t head[2] = {st.sanitize == RUNNING ? 0x8000 : 0xffff, sstat[st.sanitize]};
        memcpy(data, head, len < 4 ? len : 4);
        return 0;
    }
    return 0x4001; // invalid opcode
}

static void identify_ata(uint8_t *data) {
    uint16_t *w = (uint16_t *)data;
    memset(data, 0, 512);
    w[0] = 0x0040;
    memset(w + 10, ' ', 20);
    memset(w + 23, ' ', 48);
    memcpy(w + 27, "MEALUTDED IREV ", 14);
    w[47] = 0x8010;
    w[49] = 0x0f00;
    w[53] = 0x0007;
    w[59] = env("EMU_ATA_SANITIZE");
    w[60] = 8192;
    w[80] = 0x03f0; // up to ACS-2
    w[82] = 0x0022; // security, power management
    w[83] = 0x4400;
    w[84] = w[87] = 0x4000;
    w[85] = w[82];
    w[86] = 0x0400;
    w[89] = w[90] = 1;
    w[92] = 0xfffe;
    w[100] = 8192;
    if (env("EMU_ATA_SECURITY"))
        w[128] = 0x0021 | (st.password ? 0x2 : 0) | (env("EMU_FROZEN") ? 0x8 : 0);
    w[222] = 0x10ff;
}

static int ata(int fd, struct sg_io_hdr *io) {
    const uint8_t *cdb = io->cmdp;
    int is16 = cdb[0] == 0x85;
    uint8_t cmd = is16 ? cdb[14] : cdb[9], feat = is16 ? cdb[4] : cdb[3];
    uint8_t *data = io->dxferp, error = 0, hob_nsect = 0, lbal = 0, lbam = 0;

    switch (cmd) {
    case 0xec: // identify
        identify_ata(data);
        break;
    case 0xb4: // sanitize
        if (feat == 0x12) {
            note("ata sanitize block");
            start(0);
        } else if (feat == 0x11) {
            note("ata sanitize crypto");
            start('R');
        } else if (feat == 0) {
            advance(fd);
            if (st.sanitize == RUNNING) hob_nsect = 0x40, lbal = 0xff, lbam = 0x7f;
            if (st.sanitize == DONE) hob_nsect = 0x80;
            if (st.sanitize == FAILED) error = 4, lbal = 1;
        } else {
            error = 4;
        }
        break;
    case 0xf1: // set password
        note("ata password set");
        st.password = 1;
        break;
    case 0xf2: // unlock
        break;
    case 0xf3: // erase prepare
        st.prepared = 1;
        break;
    case 0xf4: // erase unit, bit 1 of the first byte asks for the enhanced mode
        if (env("EMU_ERASE_FAILS") || !st.password || !st.prepared) {
            error = 4;
            break;
        }
        note(data[0] & 2 ? "ata security erase enhanced" : "ata security erase normal");
        erase_media(fd, 0);
        st.password = st.prepared = 0;
        break;
    case 0xf6: // disable password
        note("ata password removed");
        st.password = 0;
        break;
    default:
        error = 4;
    }

    uint8_t *sb = io->sbp;
    memset(sb, 0, io->mx_sb_len);
    io->status = 2;
    io->host_status = 0;
    io->driver_status = 8;
    sb[0] = 0x72;
    sb[7] = 14;
    sb[8] = 0x09;
    sb[9] = 0x0c;
    sb[10] = 1;
    sb[11] = error;
    sb[12] = hob_nsect;
    sb[15] = lbal;
    sb[17] = lbam;
    sb[21] = error ? 0x51 : 0x50;
    return 0;
}

int ioctl(int fd, unsigned long request, ...) {
    va_list ap;
    va_start(ap, request);
    void *arg = va_arg(ap, void *);
    va_end(ap);

    int result;
    if ((unsigned int)request == (unsigned int)NVME_IOCTL_ID) return 1;
    load();
    if ((unsigned int)request == (unsigned int)NVME_IOCTL_ADMIN_CMD) {
        struct nvme_passthru_cmd *c = arg;
        result = nvme(fd, c->opcode, c->cdw10, (uint8_t *)(uintptr_t)c->addr, c->data_len);
    } else if ((unsigned int)request == (unsigned int)NVME_IOCTL_ADMIN64_CMD) {
        struct nvme_passthru_cmd64 *c = arg;
        result = nvme(fd, c->opcode, c->cdw10, (uint8_t *)(uintptr_t)c->addr, c->data_len);
    } else if (request == SG_IO) {
        result = ata(fd, arg);
    } else {
        int (*real)(int, unsigned long, void *) = dlsym(RTLD_NEXT, "ioctl");
        return real(fd, request, arg);
    }
    save();
    return result;
}
