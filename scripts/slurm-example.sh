#!/bin/sh
# Prepare the README examples on a shared filesystem. No jobs are submitted.
set -eu

usage="Usage: $0 [new-directory]  (default: target/slurm-example)"
if [ "$#" -gt 1 ]; then
    echo "$usage" >&2
    exit 2
fi
if [ "${1:-}" = "--help" ] || [ "${1:-}" = "-h" ]; then
    echo "$usage"
    exit 0
fi

out=${1:-target/slurm-example}
mkdir -p -- "$(dirname -- "$out")"
# Require a new directory so that existing scripts and resume logs stay intact.
mkdir -- "$out"

cat > "$out/simulation" << 'EOF'
#!/bin/bash
set -eu
if [[ $# != 1 || ! $1 =~ ^[0-9]{1,3}$ ]]; then
    echo 'Usage: ./simulation ID (0-999)' >&2
    exit 2
fi
id=$((10#$1))
if [[ ${DEMO_FAIL_ID:-} == "$id" ]]; then
    echo "id=$id failed" >&2
    exit 1
fi
printf 'id=%d square=%d\n' "$id" "$((id * id))"
EOF
chmod -- +x "$out/simulation"

cat > "$out/single.sbatch" << 'EOF'
#!/bin/bash
#SBATCH --nodes=1
#SBATCH --ntasks=1
#SBATCH --cpus-per-task=1

exec ./simulation "$SLURM_ARRAY_TASK_ID"
EOF

cat > "$out/batch.sbatch" << 'EOF'
#!/bin/bash
#SBATCH --nodes=1
#SBATCH --ntasks=1
#SBATCH --cpus-per-task=16

set -euo pipefail
run=$1
id=$SLURM_ARRAY_TASK_ID
first=$((id * 100))

seq "$first" "$((first + 99))" |
  rarallel --plain -j "$SLURM_CPUS_PER_TASK" \
    --joblog "$run/$id.tsv" --resume-failed \
    --exec ./simulation '{}'
EOF

printf 'Created simulation, single.sbatch and batch.sbatch in %s\n' "$out"
