use super::{
    Action, OperationSiteId, RegionKind, StructureMap, ValueId, ValueOrigin, ValueUse, span,
};

impl StructureMap {
    /// Verify a frozen map, including byte boundaries, bidirectional edges,
    /// region extents and local definition links.
    ///
    /// # Errors
    /// Returns the first violated static invariant.
    pub fn verify(&self) -> Result<(), &'static str> {
        if self.loops > self.regions.len() || self.incoming.len() != self.edges.len() {
            return Err("table length");
        }
        if !self.instructions.windows(2).all(|p| p[0].pc < p[1].pc) {
            return Err("instruction order");
        }
        for fact in &self.instructions {
            if let Action::Push(r) | Action::Pop(r) | Action::Result(r) = fact.action
                && r >= self.register_count
            {
                return Err("invalid stack register");
            }
        }
        let (mut pc, mut out, mut incoming) = (0, 0, 0);
        let mut seen = vec![false; self.edges.len()];
        for (i, b) in self.blocks.iter().enumerate() {
            if b.start != pc || b.end <= pc || self.instruction_fact(pc).is_none() {
                return Err("block boundary");
            }
            if b.successors.start != out || b.predecessors.start != incoming {
                return Err("edge ranges");
            }
            for e in self
                .edges
                .get(span(&b.successors))
                .ok_or("outgoing index")?
            {
                if e.source.0 as usize != i || e.target.0 as usize >= self.blocks.len() {
                    return Err("edge endpoint");
                }
            }
            for &j in self
                .incoming
                .get(span(&b.predecessors))
                .ok_or("incoming index")?
            {
                let j = j as usize;
                if self.edges.get(j).ok_or("reverse index")?.target.0 as usize != i || seen[j] {
                    return Err("reverse edge");
                }
                seen[j] = true;
            }
            pc = b.end;
            out = b.successors.end;
            incoming = b.predecessors.end;
        }
        if out as usize != self.edges.len()
            || incoming != out
            || self.instructions.last().is_some_and(|f| f.pc >= pc)
        {
            return Err("incomplete coverage");
        }
        if self
            .loop_regions()
            .windows(2)
            .any(|r| r[0].tail >= r[1].tail)
        {
            return Err("backedge order");
        }
        for (i, r) in self.regions.iter().enumerate() {
            let code = self
                .instructions
                .get(span(&r.instructions))
                .ok_or("region instructions")?;
            let blocks = self.blocks.get(span(&r.blocks)).ok_or("region blocks")?;
            let first = code.first().ok_or("empty region")?;
            let last = code.last().ok_or("empty region")?;
            if first.pc != r.head
                || last.pc != r.tail
                || blocks.first().is_none_or(|b| b.start != r.head)
                || blocks.last().is_none_or(|b| b.end != r.end)
                || code.len() != r.summary.instructions as usize
                || blocks.len() != r.summary.blocks as usize
            {
                return Err("region extent");
            }
            if (r.kind == RegionKind::Loop) != (i < self.loops)
                || (i < self.loops && last.action != Action::Jump(r.head))
            {
                return Err("backedge mismatch");
            }
        }
        for (i, v) in self.values.iter().enumerate() {
            if v.register >= self.register_count {
                return Err("invalid output register");
            }
            if v.int32.is_some() != (v.ty == super::Fact::Proven(super::SlotType::Int32))
                || v.int32.is_some_and(|r| r.min > r.max)
            {
                return Err("inconsistent integer evidence");
            }
            let id = ValueId(i as u32);
            let f = self.instruction_fact(v.pc).ok_or("definition PC")?;
            if let ValueOrigin::Operation(op) = v.origin {
                if f.action != Action::Compute(op)
                    || self
                        .sites
                        .get(op.0 as usize)
                        .is_none_or(|s| s.output != Some(id))
                {
                    return Err("operation result");
                }
            } else if f.action != Action::Define(id) {
                return Err("definition ID");
            }
            if let ValueOrigin::Move(src) = v.origin {
                self.verify_use(src, v.pc)?;
            }
        }
        for (i, site) in self.sites.iter().enumerate() {
            if self.instruction_fact(site.pc).ok_or("site PC")?.action
                != Action::Compute(OperationSiteId(i as u32))
            {
                return Err("operation ID");
            }
            self.verify_use(site.lhs, site.pc)?;
            if let Some(rhs) = site.rhs {
                self.verify_use(rhs, site.pc)?;
            }
        }
        Ok(())
    }

    fn verify_use(&self, src: ValueUse, pc: u32) -> Result<(), &'static str> {
        if src.register >= self.register_count {
            return Err("invalid input register");
        }
        if let Some(id) = src.value {
            let value = self.values.get(id.0 as usize).ok_or("input ID")?;
            if value.pc >= pc
                || value.register != src.register
                || self.block_by_pc(pc) != self.block_by_pc(value.pc)
            {
                return Err("invalid reaching definition");
            }
        }
        Ok(())
    }
}
