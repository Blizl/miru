#define _POSIX_C_SOURCE 200809L
#include <getopt.h>
#include <security/pam_appl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

struct harness_conv_ctx {
    const char *password;
    int fail_on_prompt;
};

static const char *pam_rc_name(int rc) {
    switch (rc) {
        case PAM_SUCCESS: return "PAM_SUCCESS";
        case PAM_OPEN_ERR: return "PAM_OPEN_ERR";
        case PAM_SYMBOL_ERR: return "PAM_SYMBOL_ERR";
        case PAM_SERVICE_ERR: return "PAM_SERVICE_ERR";
        case PAM_SYSTEM_ERR: return "PAM_SYSTEM_ERR";
        case PAM_BUF_ERR: return "PAM_BUF_ERR";
        case PAM_PERM_DENIED: return "PAM_PERM_DENIED";
        case PAM_AUTH_ERR: return "PAM_AUTH_ERR";
        case PAM_CRED_INSUFFICIENT: return "PAM_CRED_INSUFFICIENT";
        case PAM_AUTHINFO_UNAVAIL: return "PAM_AUTHINFO_UNAVAIL";
        case PAM_USER_UNKNOWN: return "PAM_USER_UNKNOWN";
        case PAM_MAXTRIES: return "PAM_MAXTRIES";
        case PAM_ABORT: return "PAM_ABORT";
        case PAM_IGNORE: return "PAM_IGNORE";
        case PAM_CONV_ERR: return "PAM_CONV_ERR";
        case PAM_BAD_ITEM: return "PAM_BAD_ITEM";
        default: return "PAM_OTHER";
    }
}

static const char *msg_style_name(int style) {
    switch (style) {
        case PAM_PROMPT_ECHO_OFF: return "PAM_PROMPT_ECHO_OFF";
        case PAM_PROMPT_ECHO_ON: return "PAM_PROMPT_ECHO_ON";
        case PAM_ERROR_MSG: return "PAM_ERROR_MSG";
        case PAM_TEXT_INFO: return "PAM_TEXT_INFO";
        default: return "UNKNOWN";
    }
}

static int harness_conv(
    int num_msg,
    const struct pam_message **msg,
    struct pam_response **resp,
    void *appdata_ptr
) {
    if (num_msg <= 0 || num_msg > PAM_MAX_NUM_MSG || msg == NULL || resp == NULL) {
        return PAM_CONV_ERR;
    }

    struct harness_conv_ctx *ctx = (struct harness_conv_ctx *)appdata_ptr;
    struct pam_response *reply = calloc((size_t)num_msg, sizeof(struct pam_response));
    if (reply == NULL) {
        return PAM_BUF_ERR;
    }

    for (int i = 0; i < num_msg; i++) {
        const struct pam_message *m = msg[i];
        if (m == NULL) {
            free(reply);
            return PAM_CONV_ERR;
        }
        printf("CONV_MSG style=%s text=%s\n", msg_style_name(m->msg_style), m->msg ? m->msg : "");
        fflush(stdout);

        if (m->msg_style == PAM_PROMPT_ECHO_OFF || m->msg_style == PAM_PROMPT_ECHO_ON) {
            if (ctx != NULL && ctx->fail_on_prompt && ctx->password == NULL) {
                for (int j = 0; j < i; j++) {
                    free(reply[j].resp);
                }
                free(reply);
                return PAM_CONV_ERR;
            }
            const char *pw = (ctx != NULL && ctx->password != NULL) ? ctx->password : "";
            reply[i].resp = strdup(pw);
            if (reply[i].resp == NULL) {
                for (int j = 0; j < i; j++) {
                    free(reply[j].resp);
                }
                free(reply);
                return PAM_BUF_ERR;
            }
        }
    }

    *resp = reply;
    return PAM_SUCCESS;
}

static void print_usage(const char *prog) {
    fprintf(
        stderr,
        "Usage: %s --confdir <dir> --service <svc> --user <user> [OPTIONS]\n"
        "Options:\n"
        "  --password <pw>      Password to return on PAM_PROMPT_ECHO_OFF\n"
        "  --fail-on-prompt     Return PAM_CONV_ERR if prompted without --password\n"
        "  --tty <tty>          Set PAM_TTY item\n"
        "  --rhost <host>       Set PAM_RHOST item\n"
        "  --silent             Pass PAM_SILENT flag\n"
        "  --no-acct            Skip pam_acct_mgmt call\n"
        "  --no-setcred         Skip pam_setcred call\n"
        "  -h, --help           Show help\n",
        prog
    );
}

int main(int argc, char **argv) {
    const char *confdir = NULL;
    const char *service = NULL;
    const char *user = NULL;
    const char *password = NULL;
    const char *tty = NULL;
    const char *rhost = NULL;
    int fail_on_prompt = 0;
    int silent = 0;
    int run_acct = 1;
    int run_setcred = 1;

    static struct option long_opts[] = {
        {"confdir", required_argument, NULL, 'c'},
        {"service", required_argument, NULL, 's'},
        {"user", required_argument, NULL, 'u'},
        {"password", required_argument, NULL, 'p'},
        {"tty", required_argument, NULL, 't'},
        {"rhost", required_argument, NULL, 'r'},
        {"fail-on-prompt", no_argument, NULL, 'f'},
        {"silent", no_argument, NULL, 'q'},
        {"no-acct", no_argument, NULL, 'A'},
        {"no-setcred", no_argument, NULL, 'S'},
        {"help", no_argument, NULL, 'h'},
        {NULL, 0, NULL, 0}
    };

    int opt;
    while ((opt = getopt_long(argc, argv, "c:s:u:p:t:r:fqASh", long_opts, NULL)) != -1) {
        switch (opt) {
            case 'c': confdir = optarg; break;
            case 's': service = optarg; break;
            case 'u': user = optarg; break;
            case 'p': password = optarg; break;
            case 't': tty = optarg; break;
            case 'r': rhost = optarg; break;
            case 'f': fail_on_prompt = 1; break;
            case 'q': silent = 1; break;
            case 'A': run_acct = 0; break;
            case 'S': run_setcred = 0; break;
            case 'h': print_usage(argv[0]); return 0;
            default: print_usage(argv[0]); return 2;
        }
    }

    if (confdir == NULL || service == NULL || user == NULL) {
        print_usage(argv[0]);
        return 2;
    }

    struct harness_conv_ctx conv_ctx = {
        .password = password,
        .fail_on_prompt = fail_on_prompt
    };
    struct pam_conv conv = {
        .conv = harness_conv,
        .appdata_ptr = &conv_ctx
    };

    pam_handle_t *pamh = NULL;
    int start_rc = pam_start_confdir(service, user, &conv, confdir, &pamh);
    printf("PAM_START_RC=%d (%s)\n", start_rc, pam_rc_name(start_rc));
    if (start_rc != PAM_SUCCESS || pamh == NULL) {
        fprintf(stderr, "pam_start_confdir failed: %s\n", pam_strerror(pamh, start_rc));
        return start_rc != 0 ? start_rc : 1;
    }

    if (tty != NULL) {
        int rc = pam_set_item(pamh, PAM_TTY, tty);
        if (rc != PAM_SUCCESS) {
            fprintf(stderr, "pam_set_item(PAM_TTY) failed: %s\n", pam_strerror(pamh, rc));
        }
    }
    if (rhost != NULL) {
        int rc = pam_set_item(pamh, PAM_RHOST, rhost);
        if (rc != PAM_SUCCESS) {
            fprintf(stderr, "pam_set_item(PAM_RHOST) failed: %s\n", pam_strerror(pamh, rc));
        }
    }

    int flags = silent ? PAM_SILENT : 0;
    int auth_rc = pam_authenticate(pamh, flags);
    printf("PAM_AUTHENTICATE_RC=%d (%s: %s)\n",
           auth_rc, pam_rc_name(auth_rc), pam_strerror(pamh, auth_rc));

    int setcred_rc = PAM_SUCCESS;
    if (run_setcred && auth_rc == PAM_SUCCESS) {
        setcred_rc = pam_setcred(pamh, PAM_ESTABLISH_CRED | flags);
        printf("PAM_SETCRED_RC=%d (%s: %s)\n",
               setcred_rc, pam_rc_name(setcred_rc), pam_strerror(pamh, setcred_rc));
    }

    int acct_rc = PAM_SUCCESS;
    if (run_acct) {
        acct_rc = pam_acct_mgmt(pamh, flags);
        printf("PAM_ACCT_MGMT_RC=%d (%s: %s)\n",
               acct_rc, pam_rc_name(acct_rc), pam_strerror(pamh, acct_rc));
    }

    int end_status = (auth_rc != PAM_SUCCESS) ? auth_rc : acct_rc;
    pam_end(pamh, end_status);
    fflush(stdout);
    return auth_rc == PAM_SUCCESS ? 0 : auth_rc;
}
