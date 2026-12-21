# Loaded once into the existing interactive Bash. File requests run in a subshell.
__bt_files() (
    set +eu
    set -o pipefail
    export LC_ALL=C
    id=$1 op=$2 encoded=$3 flags=${4:-0} extra=${5:--}
    saved_tty='' stage='' archive_stage='' error='' result='{"ok":true}'
    frame() { builtin printf '\036%sF{"id":"%s",%s}\037' "$__bt_token" "$id" "$1"; }
    fail() { error=$1; exit 1; }
    finish() {
        local status=$?
        trap - EXIT HUP INT TERM
        if [[ -n $saved_tty ]]; then command stty "$saved_tty" <&0; fi
        if [[ -n $archive_stage ]]; then
            command rm -r -- "$archive_stage" </dev/null 2>/dev/null
        fi
        if [[ -n $stage ]]; then
            command rm -f -- "$stage/chunk" "$stage/output/$name" "$stage/replacement" 2>/dev/null
            command rmdir -- "$stage/output" "$stage" 2>/dev/null
        fi
        if (( status )); then
            frame "\"done\":true,\"error\":\"${error:-文件操作中断}\""
        else
            frame "\"done\":true,\"result\":$result"
        fi
    }
    trap finish EXIT
    trap 'exit 1' HUP INT TERM
    stream_mode() {
        if [[ -z $saved_tty ]]; then
            saved_tty=$(command stty -g) && command stty -icanon -echo min 1 time 0 || fail '无法读取终端模式'
        fi
    }
    read_frame() {
        IFS= builtin read -r -t "$1" line && [[ $line == '#'* ]] || fail '文件操作超时或连接中断'
        line=${line#\#}
    }
    if [[ $op == manual ]]; then
        stream_mode
        frame '"ready":true'
        read_frame 5
        [[ $line =~ ^([[:xdigit:]]{32})\ ([a-z]+)\ ([A-Za-z0-9+/=]+)\ ([a-z0-9]+)\ ([A-Za-z0-9+/=-]+)$ ]] || fail '文件请求无效'
        id=${BASH_REMATCH[1]} op=${BASH_REMATCH[2]} encoded=${BASH_REMATCH[3]} flags=${BASH_REMATCH[4]} extra=${BASH_REMATCH[5]}
    fi
    decode_arg() {
        # The sentinel preserves trailing newlines in a path across command substitution.
        builtin printf '%s' "$1" | command base64 -d && builtin printf .
    }
    path=$PWD
    if [[ -n $encoded ]]; then
        path=$(decode_arg "$encoded") || fail '无法解码路径'
        path=${path%.}
    fi
    if [[ $extra != '-' ]]; then
        extra=$(decode_arg "$extra") || fail '无法解码文件参数'
        extra=${extra%.}
    fi
    unset CDPATH GLOBIGNORE
    if [[ $op == cwd || $op == list || $op == search ]]; then
        if [[ $path == '~' || $path == '~/'* ]]; then path=$HOME${path:1}; fi
        builtin cd -L -- "$path" >/dev/null && [[ -r . && -x . ]] || fail '没有权限列出目录或目录已不存在'
        if [[ $op == search ]]; then
            type -P find >/dev/null || fail '递归搜索需要 find'
        fi
        set +f
        shopt -u failglob
        shopt -s dotglob nullglob
        # Never ask stat to print filenames. Bash emits their original bytes
        # and Rust associates metadata in the same order, one batch at a time.
        batch_stat() {
            local stats=''
            ((${#group[@]})) || return 0
            if [[ -n $fmt ]]; then
                stats=$(command stat "$fmt" "$spec" "${group[@]}" 2>/dev/null) || stats=''
            fi
            builtin printf '@%s\0' "$stats"
            group=()
        }
        directory_item() {
            local kind
            if (( skip > 0 )); then ((--skip)); return 0; fi
            ((bytes+=${#item}))
            if (( count >= 2048 || bytes > 4194304 )); then limited=1; return 1; fi
            if [[ -L $item ]]; then
                if [[ -d $item ]]; then kind=D; elif [[ -f $item ]]; then kind=F; else kind=O; fi
            elif [[ -d $item ]]; then kind=d
            elif [[ -f $item ]]; then kind=f
            else kind=o; fi
            builtin printf '%s%s\0' "$kind" "${item#./}"
            group+=("$item")
            ((++count))
            if ((${#group[@]} >= 64)); then batch_stat; fi
            return 0
        }
        directory_records() {
            local item count=0 bytes=0 skip=$flags limited=0 fmt='' spec=''
            local -a group
            group=()
            if command stat -c '%A' . >/dev/null 2>&1; then
                fmt=-c spec='%A %s %Y %U'
            elif command stat -f '%Sp' . >/dev/null 2>&1; then
                fmt=-f spec='%Sp %z %m %Su'
            fi
            builtin printf '%s\0' "$PWD"
            if [[ $op == search ]]; then
                shopt -s nocasematch
                while IFS= builtin read -r -d '' item; do
                    [[ $item != . && ${item##*/} == *"$extra"* ]] || continue
                    directory_item || break
                done < <(command find . -print0 2>/dev/null)
            else
                for item in ./*; do
                    case "$item" in ./..|./.) continue;; esac
                    directory_item || break
                done
            fi
            batch_stat
            if ((limited)); then builtin printf '!\0'; fi
            return 0
        }
        raw=$(directory_records | command base64) || fail '读取目录失败，请检查 base64'
        result="{\"records\":\"${raw//$'\n'/}\",\"offset\":$flags}"
        exit 0
    fi
    valid_path() {
        [[ $1 == /* && $1 != */ && /$1/ != */../* && /$1/ != */./* ]]
    }
    valid_path "$path" || fail '需要绝对文件路径'
    occupied() { [[ -e $1 || -L $1 ]]; }
    # Check physical directories as well as names to avoid recursive copies
    # through a symlink and removing the shell's own working directory.
    contains_dir() (
        builtin cd -P -- "$2" 2>/dev/null || exit 1
        while :; do
            [[ . -ef $1 ]] && exit 0
            [[ $PWD == / ]] && exit 1
            builtin cd -P .. || exit 1
        done
    )
    case "$op" in
        mkdir)
            if [[ $flags == parents ]]; then
                [[ ! -L $path ]] && command mkdir -p -- "$path" || fail '无法建立目录，请检查权限及同名文件或链接'
            else
                command mkdir -- "$path" || fail '目录已存在或无法建立'
            fi
            exit 0;;
        create)
            ! occupied "$path" && (set -C; : > "$path") || fail '文件已存在或无法创建'
            exit 0;;
        delete)
            if [[ -d $path && ! -L $path ]]; then
                contains_dir "$path" . && fail '无法删除当前工作目录或其上级'
                if [[ $flags == recursive ]]; then
                    command rm -r -- "$path" </dev/null || fail '删除目录失败'
                else
                    command rmdir -- "$path" || fail '目录非空或没有权限'
                fi
            else
                command rm -- "$path" </dev/null || fail '文件不存在或没有权限'
            fi
            exit 0;;
        copy|move)
            valid_path "$extra" || fail '需要绝对目标路径'
            occupied "$extra" && fail '目标已存在，请更换名称'
            [[ -L $path || -d $path || -f $path ]] || fail '源文件不存在或类型不支持'
            if [[ -d $path && ! -L $path ]]; then
                parent=${extra%/*}
                contains_dir "$path" "${parent:-/}" && fail '不能复制或移动目录到自身'
                if [[ $op == move ]]; then
                    contains_dir "$path" . && fail '无法移动当前工作目录或其上级'
                fi
            fi
            if [[ $op == move ]]; then
                command mv -n -- "$path" "$extra" && ! occupied "$path" || fail '移动失败，请检查路径和权限'
            else
                command cp -RPn -- "$path" "$extra" || fail '复制失败，请检查路径和权限'
            fi
            exit 0;;
    esac
    # Read just the blocks that intersect a preview. These commands run in
    # the same file request on the foreground PTY, never in another session.
    digest_file() {
        local output
        if type -P sha256sum >/dev/null; then output=$(command sha256sum < "$1") || return 1
        elif type -P shasum >/dev/null; then output=$(command shasum -a 256 < "$1") || return 1
        else return 1; fi
        digest=${output%% *}
        [[ $digest =~ ^[0-9a-f]{64}$ ]]
    }
    # The preview and its confirmation both run in the ORIGINAL interactive
    # terminal. No archive invokes a shell, receives our terminal input, or
    # chooses where to write. Only stream regular-file contents to new files.
    if [[ $op == permissions || $op == archive ]]; then
        umask 077
        unset TAR_OPTIONS GZIP ZIPOPT UNZIP UNZIPOPT ZIPINFO ZIPINFOOPT
        export LC_ALL=C.UTF-8 COPYFILE_DISABLE=1
        set +f
        shopt -s nullglob dotglob
        shopt -u failglob
        IFS='|' builtin read -r mode owner group recurse format expected target <<< "$extra"
        require_tool() {
            type -P "$1" >/dev/null || fail "远端缺少命令 $1"
        }
        check_parents() {
            local p=${1%/*}
            while [[ -n $p && $p != / ]]; do
                [[ -d $p && ! -L $p ]] || fail '上级目录不存在或含符号链接，请选择实际目录'
                p=${p%/*}
            done
        }
        check_parents "$path"
        [[ ! -L $path && ( -f $path || -d $path ) ]] || fail '仅支持普通文件或目录，不处理符号链接'
        require_tool stat
        if command stat -c '%a' . >/dev/null 2>&1; then
            fmt=-c spec='%a|%U|%G|%s|%d|%i|%Y|%Z|%h'
        elif command stat -f '%Lp' . >/dev/null 2>&1; then
            fmt=-f spec='%Lp|%Su|%Sg|%z|%d|%i|%m|%c|%l'
        else fail '远端 stat 不支持读取权限'; fi
        entries=() nodes=() members=() skipped=0 bytes=0 total=0
        collect_node() {
            local node=$1 depth=$2 f
            if [[ -L $node ]]; then
                [[ $flags == change ]] || fail '源目录含链接，不能安全打包'
                ((++skipped))
                return
            fi
            [[ -d $node || -f $node ]] || fail '范围内含特殊文件，已停止'
            [[ ! $node =~ [[:cntrl:]] ]] || fail '文件名含控制字符，无法预览'
            (( bytes+=${#node} ))
            (( ${#nodes[@]}<512 && bytes<=98304 && depth<=64 )) || fail '范围过大，请分批操作，每批至多 512 项'
            nodes+=("$node")
            if [[ -d $node && ( $flags == pack || $recurse == 1 ) ]]; then
                [[ -x $node && -r $node ]] || fail '没有权限完整读取子目录'
                for f in "$node"/*; do
                    [[ ${f##*/} == . || ${f##*/} == .. ]] && continue
                    collect_node "$f" "$((depth+1))"
                done
            fi
        }
        collect_node "$path" 0
        metadata=$(command stat "$fmt" "$spec" "${nodes[@]}") || fail '读取属性失败，请检查权限'
        IFS='|' builtin read -r oldMode oldOwner oldGroup _ <<< "$metadata"
        i=0
        while IFS='|' builtin read -r _ _ _ n _ _ _ _ links; do
            [[ $n =~ ^[0-9]+$ && $links =~ ^[0-9]+$ && -n ${nodes[i]} ]] || fail '文件属性格式无效'
            if [[ -f ${nodes[i]} ]]; then
                [[ $links == 1 || $flags == unpack ]] || fail '范围内含多个硬链接的文件，已停止'
                (( total+=n ))
            fi
            ((++i))
        done <<< "$metadata"
        (( i==${#nodes[@]} )) || fail '无法核对范围，请重试'
        conflict=false
        digest='' parent='' backend=''
        if [[ $op == permissions ]]; then
            entries=("${nodes[@]}")
        else
            valid_path "$target" || fail '请指定目标绝对路径'
            check_parents "$target"
            parent=${target%/*}
            parent=${parent:-/}
            if occupied "$target"; then conflict=true; fi
            if [[ -d $path ]] && contains_dir "$path" "$parent"; then fail '不能将压缩包放在源目录内'; fi
            if [[ $flags == unpack || $format == gz ]]; then
                [[ -f $path ]] || fail '解压及单文件 gzip 仅适用于普通文件'
            fi
            ((total<=67108864)) || fail '源文件总计超过 64 MiB，请分批处理'
            case "$format" in
                tar|tgz) require_tool tar; backend=tar
                    [[ $format == tar ]] || require_tool gzip;;
                gz) require_tool gzip; backend=gzip;;
                zip)
                    if [[ $flags == pack ]]; then require_tool zip
                    elif [[ $(command tar --version 2>/dev/null) == *bsdtar* ]]; then backend=tar
                    else require_tool unzip; backend=unzip; fi;;
                *) fail '不支持此压缩格式';;
            esac
            if [[ $flags == pack ]]; then
                entries=("${nodes[@]}")
            else
                digest_file "$path" || fail '无法核对压缩包内容'
                require_tool head
                if [[ $backend == gzip ]]; then
                    # Limit expansion during preview too, even for concatenated streams.
                    n=$(command gzip -dc < "$path" | command head -c 67108865 | command wc -c) ||
                        fail 'gzip 压缩包损坏或解压后超过 64 MiB'
                    (( n<=67108864 )) || fail '解压后总大小超过 64 MiB'
                    entries=("${target##*/}")
                else
                    list_members() {
                        if [[ $backend == tar ]]; then command tar "-${1}tf" "$path" </dev/null
                        elif [[ $1 == v ]]; then command unzip -Z -l "$path" </dev/null
                        else command unzip -Z1 "$path" </dev/null; fi
                    }
                    listed=$(list_members '' | command head -c 524289) || fail '无法列出压缩包，文件过大、损坏或格式不支持'
                    details=$(list_members v | command head -c 524289) || fail '无法核对压缩包类型'
                    (( ${#listed}<=524288 && ${#details}<=524288 )) || fail '压缩包列表过大'
                    types=()
                    while IFS= builtin read -r detail; do
                        if [[ $backend == unzip ]]; then
                            # Info-ZIP attributes vary between DOS and Unix
                            # writers. A '?' means no Unix type was supplied.
                            [[ $detail =~ ^[^[:space:]]{3,10}[[:space:]]+[0-9]+\.[0-9]+[[:space:]] ]] || continue
                            if [[ $detail == '?'* ]]; then types+=(f); continue; fi
                        fi
                        case "$detail" in
                            d*) types+=(d);;
                            -*) types+=(f);;
                            *) fail '压缩包含链接或特殊条目，已拒绝';;
                        esac
                    done <<< "$details"
                    i=0
                    while IFS= builtin read -r member; do
                        kind=${types[i]}
                        ((++i))
                        (( i<=512 )) || fail '压缩包条目超过 512 项，请分批处理'
                        [[ $member == ./ && $kind == d ]] && continue
                        item=${member#./}
                        item=${item%/}
                        # Prevent ambiguous names, wildcards in -p/-xO arguments
                        # and path traversal. Archived metadata is never restored.
                        [[ -n $kind && -n $item && $item != /* && $item != -* &&
                           $item != *'\'* && $item != *'*'* && $item != *'?'* &&
                           $item != *'['* && $item != *':'* && $item != *'//'* &&
                           /$item/ != */../* && /$item/ != */./* && ! $item =~ [[:cntrl:]] ]] ||
                           fail '压缩包含不安全或不支持的路径'
                        for seen in "${entries[@]}"; do
                            [[ ${seen%/} != "$item" ]] || fail '压缩包内路径重复'
                            if [[ ( $seen != */ && $item == "$seen"/* ) ||
                                  ( $kind == f && $seen == "$item"/* ) ]]; then
                                fail '压缩包内文件与目录冲突'
                            fi
                        done
                        if [[ $kind == d ]]; then item+=/; fi
                        entries+=("$item")
                        members+=("$member")
                    done <<< "$listed"
                    (( i==${#types[@]} && ${#entries[@]} )) || fail '压缩包类型与条目数量不匹配或无内容'
                fi
            fi
        fi
        plan_data() { builtin printf '%s\0' "$oldMode" "$oldOwner" "$oldGroup" "${entries[@]}"; }
        fingerprint=$(
            {
                builtin printf '%s\0' "$__bt_token" "$flags" "$mode" "$owner" "$group" "$recurse" "$format" "$target" "$path" "$metadata" "$digest" "$conflict" "$skipped"
                plan_data
            } | if type -P sha256sum >/dev/null; then command sha256sum; else command shasum -a 256; fi
        ) || fail '预览需要 sha256sum 或 shasum'
        fingerprint=${fingerprint%% *}
        [[ $fingerprint =~ ^[0-9a-f]{64}$ ]] || fail '无法生成预览校验值'
        if [[ -z $expected ]]; then
            plan=$(plan_data | command base64) || fail '预览编码失败'
            result="{\"plan64\":\"${plan//$'\n'/}\",\"fingerprint\":\"$fingerprint\",\"conflict\":$conflict,\"skipped\":$skipped}"
            exit 0
        fi
        [[ $conflict == false ]] || fail '目标已存在，不能覆盖'
        [[ $expected == "$fingerprint" ]] || fail '预览后范围或参数已变更，请重新预览'
        if [[ $flags == change ]]; then
            [[ -z $mode ]] || require_tool chmod
            [[ -z $owner && -z $group ]] || require_tool chown
            # Children first. Never invoke a tool's recursive traversal.
            for (( i=${#nodes[@]}-1; i>=0; --i )); do
                item=${nodes[i]}
                check_parents "$item"
                [[ ! -L $item && ( -f $item || -d $item ) ]] || fail '文件已变化，已停止，请核对已完成部分'
                if [[ -n $owner || -n $group ]]; then
                    command chown -h "$owner${group:+:$group}" "$item" || fail '修改属主或组失败，请核对权限及已完成部分'
                fi
                if [[ -n $mode ]]; then
                    command chmod "$mode" "$item" || fail '修改权限失败，请核对权限及已完成部分'
                fi
            done
            exit 0
        fi
        # New private directory on the destination filesystem. Each file is
        # created with noclobber; no archive can supply us a symlink target.
        archive_stage=$(command mktemp -d "${parent%/}/.bastionterm-archive-XXXXXXXX") || fail '无法在目标目录暂存，请检查权限'
        out=$archive_stage/result
        if [[ $flags == pack ]]; then
            from=${path%/*}
            builtin cd -P -- "${from:-/}" || fail '无法进入压缩源目录'
            src="./${path##*/}"
            case "$format" in
                tar) command tar -cf "$out" "$src" </dev/null;;
                tgz) command tar -czf "$out" "$src" </dev/null;;
                gz) command gzip -c < "$path" > "$out";;
                zip) command zip -qry "$out.zip" "$src" </dev/null && out=$out.zip;;
            esac || fail '压缩失败，请检查权限和工具版本'
        elif [[ $format == gz ]]; then
            (ulimit -f 131072 && command gzip -dc < "$path" > "$out") || fail '解压失败或超过容量限制'
            n=$(command wc -c < "$out") || fail '核对解压大小失败'
            (( n<=67108864 )) || fail '解压后总大小超过 64 MiB'
        else
            command mkdir "$out" || fail '创建暂存目录失败'
            budget=67108864
            for (( i=0; i<${#entries[@]}; ++i )); do
                item=$out/${entries[i]}
                if [[ $item == */ ]]; then
                    command mkdir -p "${item%/}" || fail '目录条目冲突'
                    continue
                fi
                command mkdir -p "${item%/*}" || fail '目录与文件冲突'
                (
                    set -C
                    ulimit -f "$(((budget+511)/512+1))" || exit 1
                    if [[ $backend == tar ]]; then
                        command tar -xOf "$path" -- "${members[i]}" </dev/null > "$item"
                    else
                        command unzip -p -P '' "$path" "${members[i]}" </dev/null > "$item"
                    fi
                ) || fail '解压失败，条目冲突、加密或超过容量限制'
                n=$(command wc -c < "$item") || fail '核对解压大小失败'
                ((budget-=n,budget>=0)) || fail '解压后总大小超过 64 MiB'
            done
        fi
        if [[ $flags == unpack ]]; then
            previous=$digest
            digest_file "$path" && [[ $previous == "$digest" ]] || fail '压缩包内容已改变，操作已取消'
        fi
        check_parents "$target"
        occupied "$target" && fail '目标路径已占用，不能覆盖'
        if [[ -d $out ]]; then
            command mv -n "$out" "$target" && [[ ! -d $out ]] || fail '无法发布新目录，请检查权限或冲突'
        else
            command ln "$out" "$target" || fail '无法发布新文件，请检查权限或冲突'
        fi
        exit 0
    fi
    if [[ $op == preview ]]; then
        [[ -f $path && -r $path && ! -L $path ]] || fail '只能查看可读的普通文件'
        [[ $extra =~ ^(head|tail):([0-9]{1,18}):([0-9]{1,7}):([0-9]{1,9}):(0|1)$ ]] || fail '预览范围无效'
        mode=${BASH_REMATCH[1]} offset=${BASH_REMATCH[2]} length=${BASH_REMATCH[3]} first=${BASH_REMATCH[4]} hash=${BASH_REMATCH[5]}
        ((length>0 && length<=3145728)) || fail '请求范围过大'
        size=$(command stat -Lc '%s' "$path" 2>/dev/null || command stat -Lf '%z' "$path" 2>/dev/null || command wc -c < "$path") || fail '无法读取文件大小'
        size=${size//[[:space:]]/}
        [[ $size =~ ^[0-9]+$ ]] || fail '无法读取文件大小'
        digest=''
        if ((hash && size<=1048576)); then
            digest_file "$path" || fail '读取可编辑版本需要 sha256sum 或 shasum'
        fi
        if ((first>1)); then
            type -P head >/dev/null && type -P tail >/dev/null || fail '按行预览需要 head 和 tail'
            read_lines() {
                command tail -n "+$first" < "$path" | command head -c "$length"
                local -a ret=( "${PIPESTATUS[@]}" )
                ((ret[1]==0 && (ret[0]==0 || ret[0]==141)))
            }
            raw=$(read_lines | command base64) || fail '按行读取失败'
            offset=0 skip=0
        else
            if [[ $mode == tail ]]; then offset=$((size>length ? size-length : 0)); fi
            ((offset <= size)) || fail '文件长度已变化，请重新读取'
            skip=$((offset%65536))
            raw=$(command dd bs=65536 skip=$((offset/65536)) count=$(((skip+length+65535)/65536)) < "$path" 2>/dev/null | command base64) || fail '读取文件片段失败'
        fi
        result="{\"size\":$size,\"offset\":$offset,\"skip\":$skip,\"sha256\":\"$digest\",\"data\":\"${raw//$'\n'/}\"}"
        exit 0
    fi
    stream_mode
    parent=${path%/*} name=${path##*/}
    parent=${parent:-/}
    encode_path() {
        local value
        value=$(builtin printf '%s' "$1" | command base64) || return 1
        builtin printf %s "${value//$'\n'/}"
    }
    same_version() {
        local digest
        [[ -f $1 && ! -L $1 ]] || return 1
        digest=$(command "${checksum[@]}" < "$1") || return 1
        [[ ${digest%% *} == "$extra" ]]
    }
    metadata() {
        command stat -c '%u:%g:%a' "$1" 2>/dev/null || command stat -f '%u:%g:%Lp' "$1"
    }
    if [[ $op == upload ]]; then
        local -a checksum
        replace=0
        if occupied "$path"; then
            case "$flags" in
                ask|skip)
                    if [[ $flags == ask ]]; then key=conflict; else key=skipped; fi
                    result="{\"$key\":true,\"path64\":\"$(encode_path "$path")\"}"
                    exit 0;;
                rename)
                    stem=$name suffix=''
                    if [[ $name == *.* && -n ${name%.*} ]]; then stem=${name%.*} suffix=.${name##*.}; fi
                    for ((i=1;i<10000;i++)); do
                        name="$stem ($i)$suffix"
                        path="${parent%/}/$name"
                        occupied "$path" || break
                    done
                    occupied "$path" && fail '未找到可用的新名称';;
                overwrite|edit)
                    [[ -f $path && ! -L $path && -w $path ]] || fail '只能覆盖可写普通文件，不能覆盖目录或符号链接'
                    replace=1;;
                *) fail '目标已存在，请更换文件名';;
            esac
        elif [[ $flags == edit ]]; then fail '原文件已删除，请重新打开'; fi
        if type -P sha256sum >/dev/null; then checksum=(sha256sum)
        elif type -P shasum >/dev/null; then checksum=(shasum -a 256)
        else fail '上传校验需要 sha256sum 或 shasum'; fi
        if [[ $flags == edit ]]; then same_version "$path" || fail '远端文件已变化，请重新打开后再保存'; fi
        umask 077
        stage=$(command mktemp -d "${parent%/}/.bastionterm-XXXXXXXX") || fail '无法创建上传临时目录'
        command mkdir "$stage/output" && : > "$stage/output/$name" || fail '无法暂存文件'
        frame "\"result\":{\"id\":\"$id\",\"chunk_size\":49152,\"path64\":\"$(encode_path "$path")\"}"
    elif [[ $op == download ]]; then
        [[ $flags != verify || ! -L $path ]] || fail '不允许下载符号链接'
        [[ -f $path ]] && exec 3< "$path" || fail '请选择可读的普通文件'
        size=$(command stat -Lc '%s' "$path" 2>/dev/null || command stat -Lf '%z' "$path" 2>/dev/null || command wc -c < "$path") || fail '无法读取文件大小'
        frame "\"result\":{\"id\":\"$id\",\"chunk_size\":49152,\"size\":$size}"
    else fail '未知文件操作'; fi
    while :; do
        read_frame 120
        case "$op:$line" in
            *:abort) exit 0;;
            download:read)
                raw=$(command dd bs=49152 count=1 <&3 2>/dev/null | command base64) || fail '文件读取失败'
                if [[ -z $raw ]]; then
                    result='{"eof":true}'
                    if [[ $flags == verify ]]; then
                        [[ -f $path && ! -L $path ]] && digest_file "$path" || fail '下载校验需要可读的普通文件和 sha256sum 或 shasum'
                        result="{\"eof\":true,\"sha256\":\"$digest\"}"
                    fi
                    exit 0
                fi
                frame "\"result\":{\"eof\":false,\"data\":\"${raw//$'\n'/}\"}";;
            upload:finish|upload:finish\ *)
                verified=''
                if [[ $line != finish ]]; then
                    digest_file "$stage/output/$name" && [[ "finish $digest" == "$line" ]] || fail '文件校验不一致，未发布'
                    verified=$digest
                fi
                if ((replace)); then
                    [[ -f $path && ! -L $path && -w $path ]] || fail '目标已变更，请重新检查'
                    # Copy mode and ownership onto a private replacement. A
                    # successful write must not silently change either.
                    command cp -p -- "$path" "$stage/replacement" &&
                        command cat "$stage/output/$name" > "$stage/replacement" &&
                        attrs=$(metadata "$path") && [[ $attrs == "$(metadata "$stage/replacement")" ]] ||
                        fail '无法保留原文件权限及所有者'
                    if [[ $flags == edit ]]; then
                        same_version "$path" || fail '远端文件已变化，请重新打开后再保存'
                        backup=$(command mktemp -d "${parent%/}/.bastionterm-backup-XXXXXXXX") || fail '无法创建备份目录'
                        command cp -p -- "$path" "$backup/$name" && same_version "$backup/$name" &&
                            same_version "$path" || fail '原文件发生变化或备份失败，已取消保存'
                        result="{\"ok\":true,\"backup64\":\"$(encode_path "$backup/$name")\"}"
                    fi
                    if [[ -n $verified ]]; then
                        digest_file "$stage/replacement" && [[ $digest == "$verified" ]] || fail '替换文件校验失败，未发布'
                    fi
                    command mv -f -- "$stage/replacement" "$path" || fail '发布文件失败'
                else
                    command ln "$stage/output/$name" "$parent/" || fail '无法发布文件，目标已存在或文件系统不支持硬链接'
                fi
                if [[ -n $verified ]]; then
                    result="${result%?},\"sha256\":\"$verified\"}"
                fi
                exit 0;;
            upload:write\ *)
                [[ $line =~ ^write\ ([0-9]{1,5})\ ([0-9a-f]{64})$ ]] || fail '分块格式无效'
                length=$((10#${BASH_REMATCH[1]})) digest=${BASH_REMATCH[2]}
                (( length <= 49152 )) || fail '分块过大'
                block=''
                for ((remaining=length; remaining>0; remaining-=12288)); do
                    frame '"credit":true'
                    read_frame 120
                    (( ${#line} <= 16384 )) || fail '分块过大'
                    block+=$line
                done
                builtin printf '%s' "$block" | command base64 -d > "$stage/chunk" || fail '无法解码分块'
                actual=$(command "${checksum[@]}" < "$stage/chunk") || fail '无法校验分块'
                [[ ${actual%% *} == "$digest" ]] && (( $(command wc -c < "$stage/chunk") == length )) || fail '分块校验失败'
                command cat "$stage/chunk" >> "$stage/output/$name" || fail '无法写入临时文件'
                frame '"result":{"ok":true}';;
            *) fail '文件操作不匹配';;
        esac
    done
)

# The prompt is emitted by sudo itself only when it asks the controlling
# terminal for authentication. Keep stdin/askpass/custom prompt modes intact.
sudo() {
    local option status prompt skip=0
    for option in "$@"; do
        if (( skip )); then skip=0; continue; fi
        case "$option" in
            --) break ;;
            --stdin|--askpass|--prompt|--prompt=*)
                builtin command -p sudo "$@"; return $? ;;
            -u|-g|-h|-C|-D|-R|-T|-U|-r|-t|--user|--group|--host|--chdir|--chroot|--other-user|--role|--type|--close-from|--command-timeout)
                skip=1 ;;
            --*) ;;
            -*[SAp]*) builtin command -p sudo "$@"; return $? ;;
            -*) ;;
            *) break ;;
        esac
    done
    builtin printf -v prompt '\036%sF{"id":"sudo","key":"%s","user":"%%p"}\037' "$__bt_token" "$__bt_prompt_key"
    SUDO_PROMPT="$prompt" builtin command -p sudo "$@"
    status=$?
    # In a pipeline stdout may not be the terminal. Expire even when another
    # command follows sudo before the shell's next prompt.
    builtin printf '\036%sF{"id":"sudo-end","key":"%s"}\037' "$__bt_token" "$__bt_prompt_key" >/dev/tty
    return "$status"
}
