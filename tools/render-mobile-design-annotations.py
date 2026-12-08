from pathlib import Path
from reportlab.pdfgen import canvas
from reportlab.pdfbase import pdfmetrics
from reportlab.pdfbase.ttfonts import TTFont
from reportlab.lib.colors import HexColor, Color
import fitz

ROOT=Path(__file__).resolve().parents[1]
OUT=ROOT/'output/mobile-design'
PDF=ROOT/'output/pdf/linger-mobile-design-annotations.pdf'
pdfmetrics.registerFont(TTFont('UI','C:/Windows/Fonts/msyh.ttc'))
pdfmetrics.registerFont(TTFont('UIB','C:/Windows/Fonts/msyhbd.ttc'))
W,H=1440,1160
c=canvas.Canvas(str(PDF),pagesize=(W,H))
c.setTitle('Linger 手机端布局与交互标注 / Review 02')
c.setAuthor('Linger Design Review')
P={'paper':'#F5F6F9','ink':'#152039','sub':'#637089','line':'#D8DDEA','purple':'#6E5DE8',
   'bg':'#0B0F1A','surface':'#131A2B','raised':'#1A2338','text':'#E8ECF8','muted':'#8B94AD',
   'accent':'#7C6FF7','action':'#6756DD','good':'#34D399','danger':'#F87171'}

def color(v): return HexColor(P.get(v,v))
def rect(x,y,w,h,fill,stroke=None,r=0,lw=1):
    c.setFillColor(color(fill));c.setStrokeColor(color(stroke or fill));c.setLineWidth(lw)
    if r:c.roundRect(x,H-y-h,w,h,r,stroke=bool(stroke),fill=1)
    else:c.rect(x,H-y-h,w,h,stroke=bool(stroke),fill=1)
def line(x,y,x2,y2,col='line',lw=1):
    c.setStrokeColor(color(col));c.setLineWidth(lw);c.line(x,H-y,x2,H-y2)
def text(x,y,s,size=16,col='ink',bold=False):
    c.setFillColor(color(col));c.setFont('UIB' if bold else 'UI',size);c.drawString(x,H-y-size*.88,s)
def center(x,y,s,size=16,col='ink',bold=False):
    f='UIB' if bold else 'UI'; text(x-pdfmetrics.stringWidth(s,f,size)/2,y,s,size,col,bold)
def dot(x,y,r,col):
    c.setFillColor(color(col));c.circle(x,H-y,r,stroke=0,fill=1)
def wrap(s,width,size=16,bold=False):
    f='UIB' if bold else 'UI';result=[];cur=''
    for ch in s:
        if ch=='\n':result.append(cur);cur='';continue
        if pdfmetrics.stringWidth(cur+ch,f,size)>width:
            if ch in '。，；：！？、”）':
                result.append(cur+ch);cur='';continue
            result.append(cur);cur=ch
        else:cur+=ch
    if cur:result.append(cur)
    return result
def para(x,y,s,width=700,size=17,col='sub',leading=28):
    for item in wrap(s,width,size):text(x,y,item,size,col);y+=leading
    return y
def pill(x,y,w,h,label,fill='raised',fg='text',size=13,stroke=None):
    rect(x,y,w,h,fill,stroke,r=min(h/2,12));center(x+w/2,y+(h-size)/2-1,label,size,fg)
def plus(x,y,col='text',size=18):
    line(x-size/2,y,x+size/2,y,col,1.6);line(x,y-size/2,x,y+size/2,col,1.6)
def chevron(x,y,d='down',col='muted',size=5):
    if d=='down':line(x-size,y-size/2,x,y+size/2,col,1.5);line(x,y+size/2,x+size,y-size/2,col,1.5)
    elif d=='left':line(x+size/2,y-size,x-size/2,y,col,1.7);line(x-size/2,y,x+size/2,y+size,col,1.7)
def ellipsis(x,y,col='muted'):
    for i in [-5,0,5]:dot(x+i,y,1.1,col)
def searchicon(x,y,col='muted'):
    c.setStrokeColor(color(col));c.setLineWidth(1.5);c.circle(x,H-y,6,stroke=1,fill=0);line(x+4,y+4,x+9,y+9,col,1.5)
def status():
    text(23,14,'9:41',13,'text',True)
    for i,h in enumerate([4,6,8,10]):rect(313+i*4,24-h,2.5,h,'text',r=.7)
    line(337,17,345,17,'text',1.3);line(339,20,343,20,'text',1.3);dot(341,23,1,'text')
    rect(354,14,19,10,'bg','muted',r=2);rect(356,16,14,6,'text',r=1);rect(374,17,2,4,'muted',r=.5)
def homebar(): rect(135,827,120,4,'text',r=2)
def phone(x,y,s=1,draw=None):
    rect(x-7*s,y-7*s,404*s,858*s,'#FFFFFF','#D8DDEA',r=39*s,lw=1)
    c.saveState();c.translate(x,H-y);c.scale(s,s);c.translate(0,-H)
    rect(0,0,390,844,'bg',r=32)
    # Clip all content to a rounded phone display.
    p=c.beginPath();p.roundRect(0,H-844,390,844,32);c.clipPath(p,stroke=0,fill=0)
    status()
    if draw:draw()
    homebar();c.restoreState()
def avatar(x,y,letter,active=False):
    rect(x,y,36,36,'accent' if active else 'raised',r=11)
    center(x+18,y+9,letter,16,'text' if active else 'muted',True)
def home():
    # Content starts after the 40px illustrative system safe area.
    icon=ROOT/'frontend/assets/linger-icon.png'
    if icon.exists():c.drawImage(str(icon),16,H-77,24,24,mask='auto')
    text(48,53,'Linger',19,'text',True)
    text(218,57,'Cursor',14,'text');chevron(280,66)
    plus(352,65)
    rect(16,96,358,44,'surface',r=12);searchicon(34,116)
    text(52,108,'搜索会话或项目',14,'muted')
    for yy,xx in [(112,352),(117,348),(122,344)]:line(338,yy,xx,yy,'muted',1.4)
    text(29,162,'全部',14,'text',True);text(113,162,'待我回复 1',14,'muted');text(267,162,'进行中 1',14,'muted')
    rect(20,188,46,3,'accent',r=1.5)
    group(202,'shop-api','2')
    row(240,'重','重构订单模块','三处调用已调整，请确认回归范围','16:51','待你回复','accent',True)
    row(328,'批','批量任务复核','任务已完成，等你检查输出结果','昨天',None)
    group(432,'linger','2')
    row(476,'手','手机端分组','正在调整项目分组与列表规则…','16:52','进行中','good')
    row(564,'会','历史会话','上次讨论：消息镜像与离线恢复','10-28',None)
    text(66,684,'已显示当前客户端的全部会话',12,'muted')
def group(y,label,count):
    chevron(22,y+13,size=3);text(36,y+3,label,14,'text',True);text(309,y+4,count,13,'muted');ellipsis(352,y+13)
def row(y,letter,title,preview,tm,state=None,statecolor='accent',selected=False):
    if selected:rect(8,y-1,374,86,'#14172B',r=14)
    avatar(16,y+12,letter,selected)
    text(64,y+8,title,16,'text',True);text(332,y+11,tm,12,'muted')
    # Explicit truncation belongs to the sample copy; real titles may use 2 lines.
    text(64,y+34,preview,12.8,'muted')
    if state:dot(68,y+65,3,statecolor);text(77,y+57,state,12,statecolor)
    line(64,y+88,374,y+88,'#151D2D',.6)
def chathead(auto=False):
    chevron(29,66,'left',col='text',size=7)
    text(57,46,'重构订单模块',16,'text',True)
    text(57,72,'shop-api · main',13,'muted');ellipsis(353,65,'text')
    if auto:text(240,76,'自动回复已开',12,'accent')
def chatbody():
    text(164,111,'今天 16:48',12,'muted')
    rect(118,142,256,75,'raised',r=16)
    text(132,155,'检查三处调用，然后跑一轮回归。',14,'text')
    text(132,180,'保留 snapshot 的数据结构。',14,'text')
    text(16,247,'三处调用已调整完成',17,'text',True)
    text(16,283,'队首摘除与落盘已合并；超时处理',16,'text')
    text(16,308,'统一进入 ticker，原有数据结构保留。',16,'text')
    rect(16,351,358,80,'surface',r=14)
    text(32,365,'改动摘要',14,'text',True);text(287,366,'查看  ›',13,'accent')
    text(32,392,'3 个文件    +42  -18',13,'muted')
    text(16,456,'正在执行回归，结果会接在这里。',16,'text')
    text(16,486,'16:51',12,'muted')
def runtime(y=574):
    dot(24,y+22,3,'good');text(35,y+14,'正在运行测试',13,'text')
    text(233,y+14,'过程',13,'muted');pill(310,y,64,44,'停止','bg','danger',13,stroke='#5B3037')
def queue_summary(y=624):
    rect(16,y,358,44,'surface',r=12);text(29,y+13,'排队 2 条',13,'text');text(286,y+13,'展开',13,'muted');chevron(351,y+22)
def recommendations(y=676):
    for x,label in [(16,'检查改动'),(202,'运行回归')]:
        rect(x,y,172,44,'surface',r=12);text(x+14,y+13,label,13,'text');ellipsis(x+150,y+22)
def composer(y=728,draft='回复当前会话…',enabled=False,keyboard=False):
    rect(16,y,358,82,'surface',r=18)
    text(30,y+11,draft,14,'text' if enabled else 'muted')
    plus(39,y+57,'muted',16);text(70,y+49,'GPT-5 · Agent',12,'muted');chevron(173,y+57,size=4)
    pill(304,y+34,58,44,'发送','action' if enabled else 'raised','#FFFFFF' if enabled else 'muted',13)
def chat():
    chathead();chatbody();runtime();queue_summary();recommendations();composer()
def overlay(y,heading):
    c.setFillColor(Color(0,0,0,.48));c.rect(0,H-844,390,844,stroke=0,fill=1)
    rect(0,y,390,844-y,'surface',r=24)
    rect(175,y+9,40,4,'#485169',r=2)
    text(20,y+30,heading,18,'text',True)
    line(347,y+36,359,y+48,'muted',1.5);line(359,y+36,347,y+48,'muted',1.5)
def drawer(mid=True):
    chat()
    yy=390 if mid else 112
    overlay(yy,'排队消息 2')
    text(20,yy+64,'按顺序发送；展开不会暂停当前任务。',12,'muted')
    for i,title in enumerate(['检查异常分支','把改动整理成清单']):
        y=yy+102+i*112;rect(16,y,358,96,'raised',r=14)
        pill(28,y+12,24,24,str(i+1),'surface','accent',12)
        text(64,y+13,title,15,'text',True)
        text(66,y+59,'编辑',13,'muted');text(293,y+59,'撤回',13,'muted')
    if not mid:
        text(20,yy+356,'编辑第二条',13,'muted')
        rect(16,yy+384,358,102,'raised',r=14)
        text(30,yy+401,'把改动整理成清单，附上验证结果。',14,'text')
        pill(208,yy+502,72,44,'取消','raised','text');pill(290,yy+502,84,44,'保存','action','#FFFFFF')
def decision():
    chathead();text(240,76,'自动回复已暂停',12,'accent')
    text(16,121,'接下来需要确认回归范围。',15,'text')
    text(16,160,'选择后再提交；也可以自由回复。',13,'muted')
    rect(16,208,358,364,'surface',r=18)
    text(32,226,'需要你的决定',12,'accent')
    text(32,257,'这次跑哪一组回归？',18,'text',True)
    for yy,title,sub,on in [(304,'完整回归','覆盖主要流程，耗时更长',True),(394,'仅检查改动模块','快速验证本次调整',False)]:
        rect(28,yy,334,78,'#20223B' if on else 'raised','accent' if on else None,r=12)
        c.setStrokeColor(color('accent' if on else 'muted'));c.setLineWidth(1.4);c.circle(48,H-yy-24,7,stroke=1,fill=0)
        if on:dot(48,yy+24,3,'accent')
        text(66,yy+12,title,15,'text',True);text(66,yy+40,sub,12,'muted')
    text(32,495,'自由回复',13,'muted');pill(248,506,98,44,'确认选择','action','#FFFFFF')
    text(16,619,'待你回复',13,'accent')
    composer(728)
def keyboard():
    chathead();
    text(16,125,'三处调用已调整，准备运行回归。',15,'text')
    text(16,157,'16:51',12,'muted')
    runtime(302);queue_summary(354)
    composer(414,'先检查异常分支，再跑完整回归。',True)
    # Illustrative keyboard: a state diagram, not an OS screenshot.
    rect(0,512,390,332,'#202637')
    center(195,526,'系统键盘示意 · 非真机截图',11,'muted')
    for rowidx,chars in enumerate(['QWERTYUIOP','ASDFGHJKL','ZXCVBNM']):
        kw=31;gap=6;total=len(chars)*kw+(len(chars)-1)*gap;xx=(390-total)/2
        for i,ch in enumerate(chars):pill(xx+i*(kw+gap),557+rowidx*53,kw,43,ch,'#3B4358','text',14)
    pill(16,722,54,44,'123','#3B4358','text',13)
    pill(78,722,230,44,'空格','#3B4358','text',13)
    pill(316,722,58,44,'换行','#536189','text',13)
def heading(num,title,sub):
    rect(0,0,W,H,'paper')
    text(58,36,'LINGER  /  MOBILE PRODUCT DESIGN',12,'sub',True)
    text(58,68,title,32,'ink',True)
    text(58,119,sub,16,'sub')
    pill(1220,62,160,34,'REVIEW 02  ·  '+num,'#E8E8F5','purple',12)
def footer(num):
    line(58,1098,1382,1098)
    text(58,1116,'2026.10.31  ·  布局与交互提案 / 尚未实现 / 示例数据',12,'sub')
    text(1186,1116,'390 × 844 CSS px',12,'sub');text(1360,1116,num,12,'sub')
def note(n,x,y,title,body,meta=None,width=695):
    dot(x-25,y+13,14,'purple');center(x-25,y+4,str(n),13,'#FFFFFF',True)
    text(x,y,title,21,'ink',True)
    end=para(x,y+39,body,width,17,leading=29)
    if meta: pill(x,end+10,min(width,650),36,meta,'#E8EAF2','sub',13)
    return end
def leader(px,py,ny):
    dot(px,py,3,'purple');line(px,py,544,py,'#B5B6D5',1)
    line(544,py,544,ny+13,'#B5B6D5',1);line(544,ny+13,560,ny+13,'#B5B6D5',1)
def metric(x,y,label,value):
    text(x,y,label,13,'sub');text(x,y+25,value,22,'ink',True)

# 01: Home, annotated at a true 390 CSS pixel width.
heading('01','首页 / 把注意力交给会话','会话收件箱方向：保留项目结构，压缩前置工具，明确等待与运行。')
phone(110,180,1,home)
for args in [
 (1,590,200,'顶栏承担身份与切换','品牌、客户端、新建入口放在一行。客户端选择从底部打开；项目内新建仍由项目菜单提供。','顶栏 52px · 左右 16px · 每个入口 ≥44px'),
 (2,590,370,'搜索与三项状态筛选','常驻：全部、待我回复、进行中。未读与离线进入筛选面板；启用条件有可见标记，也能一键清除。','搜索 44px · 页签 44px · 首条会话 y=240，含40px安全区'),
 (3,590,558,'标题、摘要、状态各归其位','标题不再与等待徽标争宽。常规行 88px；大字模式允许自然增高。时间右对齐，状态独占辅助行。','头像 36px · 标题 16px · 摘要 13px · 状态/时间 12px'),
 (4,590,755,'列表更新要稳，返回要找得到','后台状态变化只更新局部；正在阅读时不强制重排。详情返回恢复原来的项目折叠、筛选与滚动位置。','已选条件立即响应；结果重排 160ms，不逐条错峰'),
]:note(*args)
leader(500,245,200);leader(500,357,370);leader(500,449,558);leader(500,754,755)
line(590,959,1320,959)
metric(590,984,'页面边距','16px');metric(800,984,'常规会话行','88px');metric(1055,984,'强调色的用途','动作 / 选中 / 待处理')
footer('01');c.showPage()

# 02: Chat.
heading('02','聊天页 / 读结果，做决定，发回复','让正文持续占据主体；运行、排队与输入分别承担一件事。')
phone(110,180,1,chat)
for args in [
 (1,590,199,'会话身份始终明确','顶栏保留标题与项目，设置放入会话菜单。自动回复开启时显示持续标识；切换会话不改变该会话的开关。','顶栏 56px · 返回与菜单各 44 × 44px'),
 (2,590,372,'正文与产物保持阅读节奏','助手正文 16px / 1.6 行高。长代码、过程与产物按需展开。正在读历史内容时，用“新消息”入口代替自动跳底。','阅读区随键盘自适应 · 左右 16px · 内容宽 358px'),
 (3,590,568,'一条运行状态，一条排队摘要','停止保持可直接点击。点“过程”查看执行详情；排队默认只显示数量，展开到独立面板，避免继续压缩正文。','运行 44px · 排队 44px · 无数据时整行消失'),
 (4,590,769,'输入区把主要动作还给发送','附件与快捷指令进入“＋”；模型和模式合成轻量入口。推荐回复沿用点按发送，旁边菜单提供明确的“填入”。','输入区 82px · 推荐 44px · 控件间距 ≥8px'),
]:note(*args)
leader(500,246,199);leader(500,567,372);leader(500,797,568);leader(500,952,769)
line(590,969,1320,969);text(590,990,'发送 → 已接收 → 正在回复 → 待你回复',23,'purple',True)
text(590,1034,'接收回执来自服务端；动画不制造假成功，也不阻塞下一次操作。',15,'sub')
footer('02');c.showPage()

# 03: Bottom sheet interaction.
heading('03','交互标注 / 面板跟手，内容不乱','同一套抽屉用于客户端、排队与模型设置；编辑面板优先保障输入。')
phone(77,210,.76,lambda:drawer(True))
phone(453,210,.76,lambda:drawer(False))
pill(89,881,272,36,'A  浏览档 · 约 54% 可视高度','#E8EAF2','sub',13)
pill(465,881,272,36,'B  编辑档 · 约 86% 可视高度','#E8EAF2','sub',13)
note(1,850,218,'拖动从手柄开始','只允许手柄区拖动抽屉。正文区继续使用原生滚动，避免用户滚动消息时误关面板。',width=490)
note(2,850,403,'松手后吸附到最近档位','浏览档与展开档按内容高度选择。键盘出现时只保留可输入的展开档；短屏自动降为全高。',width=490)
note(3,850,588,'关闭有明确的退路','下拉手柄、点遮罩、关闭按钮均可退出；未保存编辑先保留草稿。退出后焦点回到原入口。',width=490)
note(4,850,773,'触感来自连续与准确','拖动位移与手指保持 1:1；触边有阻尼。松手吸附 220–280ms，快速关闭/重开从当前姿态继续。',width=490)
rect(77,960,1264,90,'#E8EAF2',r=16)
text(98,978,'交互参数为初始设计值，需在真机调校',15,'ink',True)
text(98,1009,'手柄触区 72 × 44px  /  视觉手柄 40 × 4px  /  遮罩黑色约 40%  /  不缩放聊天正文',14,'sub')
footer('03');c.showPage()

# 04: Decision + keyboard states.
heading('04','状态标注 / 决策与输入各有空间','关键状态不是多加一块卡片；用替换、收敛和保留上下文来处理。')
phone(77,210,.76,decision);phone(453,210,.76,keyboard)
pill(89,881,272,36,'C  待决策 · 推荐回复被替换','#E8EAF2','sub',13)
pill(465,881,272,36,'D  键盘弹出 · 输入与停止可达','#E8EAF2','sub',13)
note(1,850,218,'先选择，再明确提交','默认不替用户选择。图示为用户已选第一项；确认按钮此时可用。选中高亮 120ms，不自动提交。',width=490)
note(2,850,403,'自由回复仍有入口','决策内容长时，在限定区域内滚动；确认固定在区域底部。键盘弹出后决策收成摘要，可再次展开。',width=490)
note(3,850,588,'跟随实际可视区域','输入区随系统键盘抬升；隐藏推荐与过程预览。运行/停止与排队摘要保留，长草稿内部滚动。',width=490)
note(4,850,773,'失败不会清掉用户的工作','发送失败保留文字和附件；保存失败留在编辑态。离线历史可读，恢复连接后不静默重发失败消息。',width=490)
rect(77,960,1264,90,'#E8EAF2',r=16)
text(98,978,'静态标注不能证明动态手感',15,'ink',True)
text(98,1009,'实现后检查：320–430px、横屏、系统大字、真机 Safari、弱网、手势取消与 reduced-motion。',14,'sub')
footer('04');c.showPage()

heading('05','动效标注 / 高级感来自操作的连续性','下面是状态分镜与起始参数，不是已运行的动态演示。')
text(77,188,'A  从会话返回列表',23,'ink',True)
for xx,label,offset in [(77,'起手 / 0%',0),(508,'拖动 / 40%',130),(939,'完成 / 100%',325)]:
    rect(xx,242,325,196,'bg',r=16)
    text(xx+18,262,'Linger  ·  会话列表',15,'muted')
    for yy in [305,353,401]:rect(xx+18,yy,277,25,'raised',r=6)
    if offset<325:
        rect(xx+offset,242,325-offset,196,'surface',r=12)
        if offset<180:text(xx+offset+16,274,'重构订单模块',15,'text',True)
        for yy in [324,355]:line(xx+offset+16,yy,xx+307,yy,'#3E4760',2)
    text(xx,460,label,15,'sub',True)
    if xx<939:text(xx+359,328,'→',26,'purple')
para(77,509,'左边缘 24px 内起手；横向位移超过 12px 且大于纵向 1.3 倍时识别。手指拖动即时跟随；松手完成或取消约 180–240ms，取消也返回当前姿态。',1250,17,leading=28)
text(77,615,'B  发送从“操作”变成“真实状态”',23,'ink',True)
stages=[('发送','点击即反馈'),('发送中','等待服务端接收'),('已接收','回执确认后出现'),('正在回复','运行状态确认后出现')]
for i,(label,desc) in enumerate(stages):
    xx=77+i*330
    pill(xx,673,242,64,label,'action' if i==0 else '#E8EAF2','#FFFFFF' if i==0 else 'ink',20)
    text(xx,756,desc,15,'sub')
    if i<3:text(xx+272,687,'→',26,'purple')
rect(77,834,1264,212,'#E8EAF2',r=16)
text(100,856,'统一动效语言',20,'ink',True)
para(100,900,'按压 80–120ms / 轻量控件 scale 0.96；页签指示器 160ms；抽屉吸附 220–280ms；图标交叉淡化 120ms。缓动建议 cubic-bezier(0.2, 0, 0, 1)。',1200,17,leading=28)
para(100,977,'减少动态效果：取消位移与缩放，状态立即更新或 ≤80ms 淡化。所有请求结果由真实回执驱动；不为展示动画延迟发送、跳转或输入。',1200,17,leading=28)
footer('05');c.showPage();c.save()

doc=fitz.open(PDF)
names=['01-home-annotated','02-chat-annotated','03-sheet-interactions','04-decision-keyboard','05-motion-storyboard']
for pg,name in zip(doc,names):
    pg.get_pixmap(matrix=fitz.Matrix(1.25,1.25),alpha=False).save(OUT/(name+'.png'))
assert len(doc)==5
for pg in doc:
    assert len(pg.get_text().strip())>200
print(str(PDF))
print('Rendered 5 annotated pages; Chinese text extraction passed.')
