//! Executor v0 operators (milestone 2.9): scan → filter → project.
//!
//! Per controller ruling recorded in [ADR-0010](
//! ../../../docs/adr/0010-executor-concurrency-model.md) directive 1, these
//! operators **implement atlas-storage's [`RowSource`] trait** so the whole
//! pipeline is homogeneous: every stage is a sync, pull-based,
//! batch-grain source that is `Send + 'static` and owns its resources.
//! The leaf is the engine's own scan ([`ScanExec`] wraps whatever
//! [`Engine::scan`](atlas_storage::Engine::scan) returned), and filtering /
//! projection consume whole [`RowBatch`]s at a time — never per-row Volcano
//! dispatch.
//!
//! Per ADR-0006 this Atlas-executor path is the milestone-2 execution route
//! for managed-table queries; the server routes SELECTs through it since
//! B10, and the passthrough fast path remains future work (milestone 3).
//!
//! Milestone: 2.9 (batch B9).

use atlas_storage::engine::{Column, RowBatch, RowSource};

use crate::error::{Error, Result};
use crate::eval::CompiledExpr;

/// Maps an executor-side failure into the [`RowSource`] trait's error type.
///
/// The ADR-0010 controller ruling has these operators implement
/// atlas-storage's trait, whose error type is pinned to
/// `atlas_storage::Error`; evaluator failures crossing an operator boundary
/// are therefore carried by message. Resolution-time failures (undefined
/// columns, unsupported shapes) never cross this boundary — they surface
/// directly from plan construction before any operator runs.
fn trait_error(err: Error) -> atlas_storage::Error {
    atlas_storage::Error::QueryFailed(format!("atlas-sql executor: {err}"))
}

/// The pipeline leaf: wraps a source opened through the engine trait and
/// passes its batches through unchanged. Exists so plans compose uniformly
/// (every stage is a [`RowSource`]) and so later stages have one type to
/// hold.
pub struct ScanExec {
    source: Box<dyn RowSource>,
}

impl ScanExec {
    /// Wraps an engine-opened scan as the plan's leaf operator.
    pub fn new(source: Box<dyn RowSource>) -> Self {
        Self { source }
    }
}

impl RowSource for ScanExec {
    fn schema(&self) -> &[Column] {
        self.source.schema()
    }

    fn next_batch(&mut self) -> atlas_storage::Result<Option<RowBatch>> {
        self.source.next_batch()
    }
}

/// Applies a compiled `WHERE` predicate as a keep-mask over each batch.
///
/// Rows whose predicate result is false-or-NULL are dropped, exactly as
/// SQLite's `WHERE` discards them. A batch whose rows are all filtered away
/// does not surface: the operator keeps pulling until it has rows or EOF,
/// so downstream stages never see empty batches (zero-row results remain
/// EOF, not an empty batch — the [`RowSource`] contract).
pub struct FilterExec {
    input: Box<dyn RowSource>,
    predicate: CompiledExpr,
}

impl FilterExec {
    /// Stacks a filter over `input`; `predicate` must be compiled against
    /// `input.schema()`.
    pub fn new(input: Box<dyn RowSource>, predicate: CompiledExpr) -> Self {
        Self { input, predicate }
    }
}

impl RowSource for FilterExec {
    fn schema(&self) -> &[Column] {
        self.input.schema()
    }

    fn next_batch(&mut self) -> atlas_storage::Result<Option<RowBatch>> {
        loop {
            let Some(batch) = self.input.next_batch()? else {
                return Ok(None);
            };
            let mask = self.predicate.eval_mask(&batch).map_err(trait_error)?;
            let kept: Vec<Vec<atlas_storage::value::Value>> = batch
                .rows
                .into_iter()
                .zip(mask)
                .filter_map(|(row, keep)| keep.then_some(row))
                .collect();
            if !kept.is_empty() {
                return Ok(Some(RowBatch { rows: kept }));
            }
        }
    }
}

/// One output column of a projection.
///
/// Direct passthrough exists for wildcard expansion and bare column
/// references: it preserves the engine-reported column metadata (`decl_type`,
/// affinity, constraints) that an evaluated expression cannot carry.
pub enum ProjectItem {
    /// Copy input column `usize` verbatim.
    Direct(usize),
    /// Evaluate a compiled expression (already resolved against the input
    /// schema at plan time).
    Expr {
        /// The resolved expression tree.
        expr: CompiledExpr,
    },
}

/// Computes the SELECT list: evaluates every expression item over each
/// batch (batch-grain) and reorders/passthrough-copies into output rows
/// matching `schema`.
pub struct ProjectExec {
    input: Box<dyn RowSource>,
    items: Vec<ProjectItem>,
    schema: Vec<Column>,
}

impl ProjectExec {
    /// Stacks a projection over `input`.
    ///
    /// `items` length defines output width; `schema` must describe the same
    /// columns in order (labels + metadata for the result set). `Direct`
    /// indexes must be valid positions in `input.schema()` — enforced here
    /// at construction because the plan builder owns both views.
    pub fn new(
        input: Box<dyn RowSource>,
        items: Vec<ProjectItem>,
        schema: Vec<Column>,
    ) -> Result<Self> {
        let width = input.schema().len();
        for item in &items {
            if let ProjectItem::Direct(index) = item
                && *index >= width
            {
                return Err(Error::Other(format!(
                    "projection column {index} out of range for input width {width}"
                )));
            }
        }
        Ok(Self {
            input,
            items,
            schema,
        })
    }
}

impl RowSource for ProjectExec {
    fn schema(&self) -> &[Column] {
        &self.schema
    }

    fn next_batch(&mut self) -> atlas_storage::Result<Option<RowBatch>> {
        let Some(batch) = self.input.next_batch()? else {
            return Ok(None);
        };
        // Batch-grain: evaluate each expression item once over the whole
        // input batch, then interleave with passthrough columns.
        let mut evaluated: Vec<Vec<atlas_storage::value::Value>> =
            Vec::with_capacity(self.items.len());
        for item in &self.items {
            match item {
                ProjectItem::Direct(_) => evaluated.push(Vec::new()),
                ProjectItem::Expr { expr } => {
                    evaluated.push(expr.eval_batch(&batch).map_err(trait_error)?)
                }
            }
        }

        let mut rows = Vec::with_capacity(batch.rows.len());
        for (row_index, row) in batch.rows.iter().enumerate() {
            let mut out = Vec::with_capacity(self.items.len());
            for (item_index, item) in self.items.iter().enumerate() {
                match item {
                    ProjectItem::Direct(index) => out.push(row[*index].clone()),
                    ProjectItem::Expr { .. } => out.push(evaluated[item_index][row_index].clone()),
                }
            }
            rows.push(out);
        }
        Ok(Some(RowBatch { rows }))
    }
}

// Compile-time proof of the ADR-0010 resource-ownership bound: concrete
// operators and boxed trait objects must be `Send + 'static` (mirrors the
// assertions carried by the SQLite backend's sources).
const _: () = {
    const fn assert_send_static<T: Send + 'static>() {}
    assert_send_static::<ScanExec>();
    assert_send_static::<FilterExec>();
    assert_send_static::<ProjectExec>();
    assert_send_static::<Box<dyn RowSource>>();
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{BinaryOperator, Expr};
    use atlas_storage::value::{Affinity, Value};

    /// Test-only in-memory source: fixed batches, fixed schema.
    struct VecSource {
        columns: Vec<Column>,
        batches: Vec<Vec<Vec<Value>>>,
        position: usize,
        exhausted: bool,
    }

    impl VecSource {
        fn new(columns: Vec<Column>, batches: Vec<Vec<Vec<Value>>>) -> Self {
            Self {
                columns,
                batches,
                position: 0,
                exhausted: false,
            }
        }
    }

    impl RowSource for VecSource {
        fn schema(&self) -> &[Column] {
            &self.columns
        }

        fn next_batch(&mut self) -> atlas_storage::Result<Option<RowBatch>> {
            if self.exhausted || self.position >= self.batches.len() {
                self.exhausted = true;
                return Ok(None);
            }
            let batch = self.batches[self.position].clone();
            self.position += 1;
            Ok(Some(RowBatch { rows: batch }))
        }
    }

    fn col(name: &str) -> Column {
        Column {
            name: name.to_owned(),
            decl_type: String::new(),
            affinity: Affinity::Blob,
            not_null: false,
            primary_key: false,
            default_sql: None,
        }
    }

    fn column_expr(name: &str, columns: &[Column]) -> CompiledExpr {
        CompiledExpr::compile(
            &Expr::ColumnRef {
                table: None,
                name: name.to_owned(),
            },
            &crate::eval::InputSchema {
                columns,
                relations: &[],
            },
        )
        .unwrap()
    }

    fn drain(source: &mut dyn RowSource) -> Vec<Vec<Value>> {
        let mut rows = Vec::new();
        while let Some(batch) = source.next_batch().unwrap() {
            rows.extend(batch.rows);
        }
        rows
    }

    #[test]
    fn filter_keeps_only_truthy_rows_across_batches() {
        let columns = vec![col("a")];
        let predicate = column_expr("a", &columns);
        let mut filter = FilterExec::new(
            Box::new(VecSource::new(
                columns.clone(),
                // Batch 1 keeps its first row; batch 2 keeps its second.
                vec![
                    vec![vec![Value::Integer(1)], vec![Value::Integer(0)]],
                    vec![vec![Value::Null], vec![Value::Integer(2)]],
                ],
            )),
            predicate,
        );
        assert_eq!(
            drain(&mut filter),
            vec![vec![Value::Integer(1)], vec![Value::Integer(2)]]
        );
        // EOF is stable.
        assert!(filter.next_batch().unwrap().is_none());
    }

    #[test]
    fn filter_never_emits_an_empty_batch() {
        // Every row of the middle batch filters away; the operator must
        // keep pulling rather than surfacing a zero-row batch.
        let columns = vec![col("a")];
        let predicate = column_expr("a", &columns);
        let mut filter = FilterExec::new(
            Box::new(VecSource::new(
                columns.clone(),
                // Middle batch filters away entirely: never surfaces.
                vec![
                    vec![],
                    vec![vec![Value::Integer(0)]],
                    vec![vec![Value::Integer(7)]],
                    vec![],
                ],
            )),
            predicate,
        );
        assert_eq!(drain(&mut filter), vec![vec![Value::Integer(7)]]);
    }

    #[test]
    fn project_interleaves_passthrough_and_expression_columns() {
        let columns = vec![col("a"), col("b")];
        let doubled = CompiledExpr::compile(
            &Expr::BinaryOp {
                op: BinaryOperator::Mul,
                lhs: Box::new(Expr::ColumnRef {
                    table: None,
                    name: "b".to_owned(),
                }),
                rhs: Box::new(Expr::Literal(Value::Integer(10))),
            },
            &crate::eval::InputSchema {
                columns: &columns,
                relations: &[],
            },
        )
        .unwrap();
        let items = vec![ProjectItem::Direct(1), ProjectItem::Expr { expr: doubled }];
        let schema = vec![col("b"), col("b_x10")];
        let mut project = ProjectExec::new(
            Box::new(VecSource::new(
                columns,
                vec![vec![vec![Value::Integer(1), Value::Integer(2)]]],
            )),
            items,
            schema,
        )
        .unwrap();
        assert_eq!(project.schema()[0].name, "b");
        assert_eq!(project.schema()[1].name, "b_x10");
        assert_eq!(
            drain(&mut project),
            vec![vec![Value::Integer(2), Value::Integer(20)]]
        );
    }

    #[test]
    fn project_rejects_out_of_range_direct_indexes() {
        let columns = vec![col("a")];
        let err = ProjectExec::new(
            Box::new(VecSource::new(columns, vec![vec![]])),
            vec![ProjectItem::Direct(3)],
            vec![col("x")],
        )
        .err()
        .expect("out-of-range index must fail at construction");
        assert!(matches!(err, Error::Other(_)));
    }

    #[test]
    fn scan_exec_delegates_to_its_source() {
        let columns = vec![col("a")];
        let mut scan = ScanExec::new(Box::new(VecSource::new(
            columns.clone(),
            vec![vec![vec![Value::Integer(1)]]],
        )));
        assert_eq!(scan.schema(), columns.as_slice());
        assert_eq!(drain(&mut scan), vec![vec![Value::Integer(1)]]);
    }
}
